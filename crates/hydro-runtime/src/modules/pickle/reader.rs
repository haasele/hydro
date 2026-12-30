//! Native CPython-compatible pickle reader (protocols 0 through 5).
//!
//! Decodes directly from bytes or from a file-like object, supporting exact
//! sequential reads from native files, `io.BytesIO`, and generic objects that
//! expose `read`/`readline`. All decoded values are traced through the runtime
//! collector while they live on the decoder stack or in temporary roots.

use super::*;
use super::opcodes as op;

fn fail<T>(message: &str) -> Result<T, ()> {
    pickle_unpickling_error(message);
    Err(())
}

fn fail_msg<T>(tag: u32, message: &str) -> Result<T, ()> {
    crate::exc::raise_with_message(tag, message);
    Err(())
}

fn truncated<T>() -> Result<T, ()> {
    fail("pickle data was truncated")
}

fn wire_str(bytes: &[u8]) -> i64 {
    if bytes.is_ascii() {
        value::str_alloc_ascii_bytes(bytes)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        value::str_alloc_slice(text)
    } else {
        value::str_from_bytes(bytes)
    }
}

fn memo_key_index(key: i64) -> Option<i64> {
    value::as_integer(key)
}

fn bytes_from_result(result: i64) -> Result<Vec<u8>, ()> {
    if let Some(bytes) = value::as_bytes(result) {
        return Ok(bytes.to_vec());
    }
    if let Some(view) = value::as_memoryview(result) {
        return match value::memoryview_bytes(view) {
            Ok(bytes) => Ok(bytes),
            Err(message) => fail_msg(crate::exc::VALUE_ERROR, message),
        };
    }
    if value::as_str(result).is_some() {
        return fail_msg(
            crate::exc::TYPE_ERROR,
            "a bytes-like object is required, not 'str'",
        );
    }
    let ty = value::type_name(result);
    fail_msg(
        crate::exc::TYPE_ERROR,
        &format!("a bytes-like object is required, not '{ty}'"),
    )
}

enum Input<'a> {
    Bytes { data: &'a [u8], pos: usize },
    Native(i64),
    BytesIo { instance: i64, data: Vec<u8> },
    Generic(i64),
}

impl<'a> Input<'a> {
    fn bytes(data: &'a [u8]) -> Self {
        Input::Bytes { data, pos: 0 }
    }

    fn file(file: i64) -> Result<Input<'static>, ()> {
        if let Some(state) = value::as_file(file) {
            if !state.binary() {
                return fail_msg(
                    crate::exc::TYPE_ERROR,
                    "a bytes-like object is required, not 'str'",
                );
            }
            return Ok(Input::Native(file));
        }
        if crate::modules::io::memio_bytes_instance(file) {
            if crate::modules::io::io_open_check(file).is_some() {
                return Err(());
            }
            let data = crate::modules::io::memio_export_snapshot(file).unwrap_or_default();
            return Ok(Input::BytesIo { instance: file, data });
        }
        Ok(Input::Generic(file))
    }

    fn read_byte(&mut self) -> Result<Option<u8>, ()> {
        match self {
            Input::Bytes { data, pos } => {
                if *pos >= data.len() {
                    return Ok(None);
                }
                let byte = data[*pos];
                *pos += 1;
                Ok(Some(byte))
            }
            Input::Native(file) => {
                let Some(state) = value::as_file(*file) else {
                    return fail_msg(crate::exc::TYPE_ERROR, "file is no longer readable");
                };
                match state.read_bytes(Some(1)) {
                    Ok(bytes) => Ok(bytes.first().copied()),
                    Err(error) => {
                        value::raise_file_error(error);
                        Err(())
                    }
                }
            }
            Input::BytesIo { instance, data } => {
                if crate::modules::io::io_open_check(*instance).is_some() {
                    return Err(());
                }
                let pos = crate::modules::io::io_pos(*instance);
                if pos >= data.len() {
                    return Ok(None);
                }
                let byte = data[pos];
                crate::modules::io::io_set_pos(*instance, pos + 1);
                Ok(Some(byte))
            }
            Input::Generic(file) => {
                let one = value::encode_int(1).unwrap_or(NONE);
                let roots = crate::heap::root_values(&[one]);
                let result = crate::core::methods::call(
                    *file,
                    b"read".as_ptr(),
                    4,
                    1,
                    &one as *const i64,
                );
                crate::heap::release_roots(roots);
                if crate::exc::pending() {
                    return Err(());
                }
                let bytes = bytes_from_result(result)?;
                Ok(bytes.first().copied())
            }
        }
    }

    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, ()> {
        if n == 0 {
            return Ok(Vec::new());
        }
        if n > i64::MAX as usize {
            return fail("pickle data was truncated");
        }
        match self {
            Input::Bytes { data, pos } => {
                let end = match pos.checked_add(n) {
                    Some(end) if end <= data.len() => end,
                    _ => return truncated(),
                };
                let bytes = data[*pos..end].to_vec();
                *pos = end;
                Ok(bytes)
            }
            Input::Native(file) => {
                let Some(state) = value::as_file(*file) else {
                    return fail_msg(crate::exc::TYPE_ERROR, "file is no longer readable");
                };
                match state.read_bytes(Some(n as i64)) {
                    Ok(mut bytes) => {
                        if bytes.len() < n {
                            return truncated();
                        }
                        bytes.truncate(n);
                        Ok(bytes)
                    }
                    Err(error) => {
                        value::raise_file_error(error);
                        Err(())
                    }
                }
            }
            Input::BytesIo { instance, data } => {
                if crate::modules::io::io_open_check(*instance).is_some() {
                    return Err(());
                }
                let pos = crate::modules::io::io_pos(*instance);
                let end = match pos.checked_add(n) {
                    Some(end) if end <= data.len() => end,
                    _ => return truncated(),
                };
                let out = data[pos..end].to_vec();
                crate::modules::io::io_set_pos(*instance, end);
                Ok(out)
            }
            Input::Generic(file) => {
                let arg = if let Some(tagged) = value::encode_int(n as i64) {
                    tagged
                } else {
                    value::bigint_new(BigInt::from(n as u64))
                };
                let roots = crate::heap::root_values(&[arg]);
                let result = crate::core::methods::call(
                    *file,
                    b"read".as_ptr(),
                    4,
                    1,
                    &arg as *const i64,
                );
                crate::heap::release_roots(roots);
                if crate::exc::pending() {
                    return Err(());
                }
                let mut bytes = bytes_from_result(result)?;
                if bytes.len() < n {
                    return truncated();
                }
                bytes.truncate(n);
                Ok(bytes)
            }
        }
    }

    fn read_line(&mut self) -> Result<Vec<u8>, ()> {
        match self {
            Input::Bytes { data, pos } => {
                if *pos >= data.len() {
                    return truncated();
                }
                let rest = &data[*pos..];
                let Some(index) = rest.iter().position(|&byte| byte == b'\n') else {
                    return truncated();
                };
                let end = *pos + index + 1;
                let line = data[*pos..end].to_vec();
                *pos = end;
                Ok(line)
            }
            Input::Native(file) => {
                let Some(state) = value::as_file(*file) else {
                    return fail_msg(crate::exc::TYPE_ERROR, "file is no longer readable");
                };
                match state.readline_bytes(None) {
                    Ok(Some(bytes)) => {
                        if bytes.last() != Some(&b'\n') {
                            return truncated();
                        }
                        Ok(bytes)
                    }
                    Ok(None) => truncated(),
                    Err(error) => {
                        value::raise_file_error(error);
                        Err(())
                    }
                }
            }
            Input::BytesIo { instance, data } => {
                if crate::modules::io::io_open_check(*instance).is_some() {
                    return Err(());
                }
                let pos = crate::modules::io::io_pos(*instance);
                if pos >= data.len() {
                    return truncated();
                }
                let Some(index) = data[pos..].iter().position(|&byte| byte == b'\n') else {
                    return truncated();
                };
                let end = pos + index + 1;
                let line = data[pos..end].to_vec();
                crate::modules::io::io_set_pos(*instance, end);
                Ok(line)
            }
            Input::Generic(file) => {
                let result = crate::core::methods::call(
                    *file,
                    b"readline".as_ptr(),
                    8,
                    0,
                    std::ptr::null(),
                );
                if crate::exc::pending() {
                    return Err(());
                }
                let bytes = bytes_from_result(result)?;
                if bytes.last() != Some(&b'\n') {
                    return truncated();
                }
                Ok(bytes)
            }
        }
    }
}

fn attribute_present(obj: i64, name: &str) -> Result<bool, ()> {
    let _ = crate::core::methods::getattr(obj, name.as_ptr(), name.len());
    if crate::exc::pending() {
        if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
            crate::exc::clear();
            return Ok(false);
        }
        return Err(());
    }
    Ok(true)
}

fn validate_file_attributes(file: i64) -> Result<(), ()> {
    let has_read = attribute_present(file, "read")?;
    let has_readline = attribute_present(file, "readline")?;
    if !has_read || !has_readline {
        return fail_msg(
            crate::exc::TYPE_ERROR,
            "file must have 'read' and 'readline' attributes",
        );
    }
    Ok(())
}

fn optional_attr(obj: i64, name: &str) -> Result<Option<i64>, ()> {
    let result = crate::core::methods::getattr(obj, name.as_ptr(), name.len());
    if crate::exc::pending() {
        if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
            crate::exc::clear();
            return Ok(None);
        }
        return Err(());
    }
    Ok(Some(result))
}

fn parse_bigint_line(body: &[u8]) -> Result<BigInt, ()> {
    let Ok(text) = std::str::from_utf8(body) else {
        return fail_msg(crate::exc::VALUE_ERROR, "could not convert string to int");
    };
    match value::parse_decimal_int(text.trim()) {
        Some(number) => Ok(number),
        None => fail_msg(crate::exc::VALUE_ERROR, "could not convert string to int"),
    }
}

fn parse_index_line(body: &[u8]) -> Result<i64, ()> {
    let number = parse_bigint_line(body)?;
    match i64::try_from(&number) {
        Ok(index) => Ok(index),
        Err(_) => {
            let display = String::from_utf8_lossy(body).trim().to_string();
            fail_msg(
                crate::exc::VALUE_ERROR,
                &format!("invalid literal for int() with base 10: '{display}'"),
            )
        }
    }
}

fn pair(module: &str, name: &str) -> (String, String) {
    (module.to_string(), name.to_string())
}

fn legacy_mapping(module: &str, name: &str) -> (String, String) {
    match (module, name) {
        ("__builtin__", "xrange") | ("builtins", "xrange") => return pair("builtins", "range"),
        ("__builtin__", "reduce") => return pair("functools", "reduce"),
        ("__builtin__", "intern") => return pair("sys", "intern"),
        ("__builtin__", "unichr") => return pair("builtins", "chr"),
        ("__builtin__", "unicode") => return pair("builtins", "str"),
        ("__builtin__", "long") => return pair("builtins", "int"),
        ("__builtin__", "basestring") => return pair("builtins", "str"),
        ("itertools", "izip") => return pair("builtins", "zip"),
        ("itertools", "imap") => return pair("builtins", "map"),
        ("itertools", "ifilter") => return pair("builtins", "filter"),
        ("itertools", "ifilterfalse") => return pair("itertools", "filterfalse"),
        ("itertools", "izip_longest") => return pair("itertools", "zip_longest"),
        ("UserDict", "IterableUserDict") | ("UserDict", "UserDict") => {
            return pair("collections", "UserDict")
        }
        ("UserList", "UserList") => return pair("collections", "UserList"),
        ("UserString", "UserString") => return pair("collections", "UserString"),
        ("whichdb", "whichdb") => return pair("dbm", "whichdb"),
        ("_socket", "fromfd") => return pair("socket", "fromfd"),
        ("_multiprocessing", "Connection") => {
            return pair("multiprocessing.connection", "Connection")
        }
        ("multiprocessing.process", "Process") => {
            return pair("multiprocessing.context", "Process")
        }
        ("multiprocessing.forking", "Popen") => {
            return pair("multiprocessing.popen_fork", "Popen")
        }
        ("socket", "_socketobject") => return pair("socket", "SocketType"),
        ("urllib", "ContentTooShortError") => {
            return pair("urllib.error", "ContentTooShortError")
        }
        ("urllib", "getproxies") => return pair("urllib.request", "getproxies"),
        ("urllib", "pathname2url") => return pair("urllib.request", "pathname2url"),
        ("urllib", "url2pathname") => return pair("urllib.request", "url2pathname"),
        ("urllib", "urlcleanup") => return pair("urllib.request", "urlcleanup"),
        ("urllib", "urlopen") => return pair("urllib.request", "urlopen"),
        ("urllib", "urlretrieve") => return pair("urllib.request", "urlretrieve"),
        ("urllib", "quote") => return pair("urllib.parse", "quote"),
        ("urllib", "quote_plus") => return pair("urllib.parse", "quote_plus"),
        ("urllib", "unquote") => return pair("urllib.parse", "unquote"),
        ("urllib", "unquote_plus") => return pair("urllib.parse", "unquote_plus"),
        ("urllib", "urlencode") => return pair("urllib.parse", "urlencode"),
        ("urllib2", "HTTPError") => return pair("urllib.error", "HTTPError"),
        ("urllib2", "URLError") => return pair("urllib.error", "URLError"),
        ("exceptions", "StandardError") => return pair("builtins", "Exception"),
        ("multiprocessing", "AuthenticationError") => {
            return pair("multiprocessing.context", "AuthenticationError")
        }
        ("multiprocessing", "BufferTooShort") => {
            return pair("multiprocessing.context", "BufferTooShort")
        }
        ("multiprocessing", "ProcessError") => {
            return pair("multiprocessing.context", "ProcessError")
        }
        ("multiprocessing", "TimeoutError") => {
            return pair("multiprocessing.context", "TimeoutError")
        }
        (_, _) => {}
    }
    if module == "__builtin__" || module == "exceptions" {
        return pair("builtins", name);
    }
    let mapped = match module {
        "__builtin__" => Some("builtins"),
        "copy_reg" => Some("copyreg"),
        "Queue" => Some("queue"),
        "SocketServer" => Some("socketserver"),
        "ConfigParser" => Some("configparser"),
        "repr" => Some("reprlib"),
        "thread" => Some("_thread"),
        "dummy_thread" => Some("_dummy_thread"),
        "dbhash" => Some("dbm.bsd"),
        "dumbdbm" => Some("dbm.dumb"),
        "dbm" => Some("dbm.ndbm"),
        "gdbm" => Some("dbm.gnu"),
        "xmlrpclib" => Some("xmlrpc.client"),
        "SimpleXMLRPCServer" => Some("xmlrpc.server"),
        "httplib" => Some("http.client"),
        "htmlentitydefs" => Some("html.entities"),
        "HTMLParser" => Some("html.parser"),
        "Cookie" => Some("http.cookies"),
        "cookielib" => Some("http.cookiejar"),
        "BaseHTTPServer" => Some("http.server"),
        "SimpleHTTPServer" | "CGIHTTPServer" => Some("http.server"),
        "test.test_support" => Some("test.support"),
        "commands" => Some("subprocess"),
        "urlparse" => Some("urllib.parse"),
        "robotparser" => Some("urllib.robotparser"),
        "urllib2" => Some("urllib.request"),
        "anydbm" => Some("dbm"),
        "_abcoll" => Some("collections.abc"),
        "cPickle" => Some("pickle"),
        "_elementtree" => Some("xml.etree.ElementTree"),
        "UserDict" | "UserList" | "UserString" => Some("collections"),
        "whichdb" => Some("dbm"),
        "StringIO" | "cStringIO" => Some("io"),
        _ => None,
    };
    if let Some(mapped) = mapped {
        return pair(mapped, name);
    }
    pickle_legacy_global_name(module, name)
}

/// Reports whether a `__main__` function name is known to the process
/// function cache or registered for spawn, so the pickle reader will be able
/// to resolve a `STACK_GLOBAL`/`GLOBAL` reference after `loads`.
fn is_synthetic_qualname(name: &str) -> bool {
    name.split('.').any(|part| part.starts_with('<'))
}

pub(super) fn main_function_known(name: &str) -> bool {
    if is_synthetic_qualname(name) {
        return false;
    }
    let leaf = name.rsplit('.').next().unwrap_or(name);
    cached_main_function(name, leaf).is_some() || crate::spawn::lookup(leaf).is_some()
}

/// Whether `value` is the `__main__` function pickled as `name`.
fn is_main_function(value: i64, name: &str, leaf: &str) -> bool {
    if value::as_function(value).is_none() {
        return false;
    }
    let qualname = value::function_qualname(value);
    (qualname == name || qualname == leaf)
        && value::function_module(value).and_then(value::as_str) == Some("__main__")
}

/// Functions found by [`cached_main_function`] at one version of the globals.
struct MainFunctions {
    version: u64,
    by_name: HashMap<String, i64>,
}

static MAIN_FUNCTIONS: Mutex<Option<MainFunctions>> = Mutex::new(None);

/// Finds the `__main__` function `name` in the process function cache.
///
/// The cache holds every function the program evaluated, so a hit is
/// remembered until the globals change: a process pool looks up the same
/// function for each task.
fn cached_main_function(name: &str, leaf: &str) -> Option<i64> {
    let version = crate::core::globals::version();
    let remembered = lock_main_functions()
        .as_ref()
        .filter(|known| known.version == version)
        .and_then(|known| known.by_name.get(name).copied());
    // The program may have renamed the function in the meantime.
    if let Some(value) = remembered.filter(|value| is_main_function(*value, name, leaf)) {
        return Some(value);
    }
    let found = crate::core::globals::function_cache_values()
        .into_iter()
        .find(|value| is_main_function(*value, name, leaf))?;
    let mut known = lock_main_functions();
    match known.as_mut().filter(|known| known.version == version) {
        Some(known) => {
            known.by_name.insert(name.to_string(), found);
        }
        None => {
            *known = Some(MainFunctions {
                version,
                by_name: HashMap::from([(name.to_string(), found)]),
            });
        }
    }
    Some(found)
}

fn lock_main_functions() -> MutexGuard<'static, Option<MainFunctions>> {
    MAIN_FUNCTIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn resolve_global(module: &str, name: &str, proto: i64) -> Result<i64, ()> {
    let marker = crate::heap::root_values(&[]);
    let result = resolve_global_inner(module, name, proto);
    crate::heap::release_roots(marker);
    result
}

/// Resolves a top-level `__main__` function through the process function
/// cache when its module binding was only lowered into JIT locals.
fn resolve_main_function(name: &str) -> Option<i64> {
    if is_synthetic_qualname(name) {
        return None;
    }
    let leaf = name.rsplit('.').next().unwrap_or(name);
    if let Some(function) = cached_main_function(name, leaf) {
        return Some(function);
    }
    // A `def` first evaluated after the workers forked is absent from the
    // inherited function cache, but its wrapper is registered at program start.
    let (wrapper, arity) = crate::spawn::lookup(leaf)?;
    let function = value::function_new_with_flags(wrapper, arity, leaf.to_string(), 0);
    let roots = crate::heap::root_values(std::slice::from_ref(&function));
    let module = value::str_alloc("__main__".to_string());
    value::function_set_module(function, module);
    crate::heap::release_roots(roots);
    Some(function)
}

fn resolve_global_inner(module: &str, name: &str, proto: i64) -> Result<i64, ()> {
    let module_value = match crate::modules::registry_lookup(module) {
        Some(module_value) if module_value != NONE => module_value,
        _ => {
            let module_arg = value::str_alloc(module.to_string());
            crate::heap::push_scoped_root(module_arg);
            let imported =
                crate::modules::builtins::import_from_core(std::slice::from_ref(&module_arg));
            if crate::exc::pending() {
                return Err(());
            }
            imported
        }
    };
    crate::heap::push_scoped_root(module_value);
    if proto >= 4 && name.contains('.') {
        let mut current = module_value;
        for part in name.split('.') {
            let next = crate::core::methods::getattr(current, part.as_ptr(), part.len());
            if crate::exc::pending() {
                if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
                    crate::exc::clear();
                    if let Some(local) = super::resolve_live_frame_name(module, name) {
                        return Ok(local);
                    }
                    if module == "__main__" {
                        if let Some(local) = resolve_main_function(name) {
                            return Ok(local);
                        }
                    }
                    crate::exc::raise_with_message(
                        crate::exc::ATTRIBUTE_ERROR,
                        &format!("Can't resolve path '{}' on module '{}'", name, module),
                    );
                }
                return Err(());
            }
            current = next;
            crate::heap::push_scoped_root(current);
        }
        return Ok(current);
    }
    let result = crate::core::methods::getattr(module_value, name.as_ptr(), name.len());
    if crate::exc::pending() {
        if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
            let message = value::to_string(crate::exc::pending_value());
            crate::exc::clear();
            if let Some(local) = super::resolve_live_frame_name(module, name) {
                return Ok(local);
            }
            if module == "__main__" {
                if let Some(local) = resolve_main_function(name) {
                    return Ok(local);
                }
            }
            crate::exc::raise_with_message(crate::exc::ATTRIBUTE_ERROR, &message);
        }
        return Err(());
    }
    Ok(result)
}

fn mapping_entries(mapping: i64) -> Result<Option<Vec<(i64, i64)>>, ()> {
    if let Some(entries) = value::as_dict(mapping) {
        return Ok(Some(entries.to_vec()));
    }
    if let Some((entries, _)) = value::as_defaultdict(mapping) {
        return Ok(Some(entries.to_vec()));
    }
    let items_fn = match optional_attr(mapping, "items")? {
        Some(items_fn) => items_fn,
        None => return Ok(None),
    };
    let roots = crate::heap::root_values(&[mapping, items_fn]);
    let result = crate::builtins::call(items_fn, 0, std::ptr::null());
    crate::heap::release_roots(roots);
    if crate::exc::pending() {
        return Err(());
    }
    crate::heap::push_scoped_root(result);
    let iterator = crate::iter::iter_new(result);
    if crate::exc::pending() {
        return Err(());
    }
    crate::heap::push_scoped_root(iterator);
    let mut pairs = Vec::new();
    loop {
        let mut item = NONE;
        let status = crate::iter::iter_next(iterator, &mut item);
        if crate::exc::pending() {
            return Err(());
        }
        if status == 0 {
            break;
        }
        crate::heap::push_scoped_root(item);
        let pair = match value::as_tuple(item) {
            Some(items) if items.len() == 2 => items,
            _ => match value::as_list(item) {
                Some(items) if items.len() == 2 => items,
                _ => return fail("state is not a dictionary"),
            },
        };
        pairs.push((pair[0], pair[1]));
    }
    Ok(Some(pairs))
}

fn truthy_checked(v: i64) -> Result<bool, ()> {
    let result = value::truthy(v);
    if crate::exc::pending() {
        return Err(());
    }
    Ok(result)
}

fn instantiate(klass: i64, args: &[i64]) -> Result<i64, ()> {
    if args.is_empty()
        && value::as_class(klass).is_some()
        && optional_attr(klass, "__getinitargs__")?.is_none()
    {
        let new = crate::core::methods::getattr(klass, b"__new__".as_ptr(), 7);
        if crate::exc::pending() {
            return Err(());
        }
        crate::heap::push_scoped_root(new);
        let call_args = [klass];
        let result = crate::builtins::call(new, 1, call_args.as_ptr());
        if crate::exc::pending() {
            return Err(());
        }
        return Ok(result);
    }
    let result = crate::builtins::call(
        klass,
        args.len(),
        if args.is_empty() {
            std::ptr::null()
        } else {
            args.as_ptr()
        },
    );
    if crate::exc::pending() {
        return Err(());
    }
    Ok(result)
}

enum FrameData<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl<'a> FrameData<'a> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            FrameData::Borrowed(bytes) => bytes,
            FrameData::Owned(bytes) => bytes.as_slice(),
        }
    }
}

fn dict_int_lookup(dict: i64, code: i64) -> Option<i64> {
    let entries = value::as_dict(dict)?;
    for &(key, item) in entries {
        if value::as_integer(key) == Some(code) {
            return Some(item);
        }
        if let Some(number) = value::as_bigint(key) {
            if *number == BigInt::from(code) {
                return Some(item);
            }
        }
    }
    None
}

struct Decoder<'a> {
    input: Input<'a>,
    frames: Vec<(FrameData<'a>, usize)>,
    stack: Vec<i64>,
    marks: Vec<usize>,
    memo: i64,
    memo_cache: Vec<Option<i64>>,
    root_mark: usize,
    instance: Option<i64>,
    proto: i64,
    fix_imports: bool,
    encoding: String,
    errors: String,
    buffers: Option<i64>,
}

impl<'a> Decoder<'a> {
    fn new(
        input: Input<'a>,
        memo: i64,
        instance: Option<i64>,
        fix_imports: bool,
        encoding: String,
        errors: String,
        buffers: i64,
    ) -> Result<Self, ()> {
        let buffer_iterator = if buffers == NONE {
            None
        } else {
            let iterator = crate::iter::iter_new(buffers);
            if crate::exc::pending() {
                return Err(());
            }
            crate::heap::push_scoped_root(iterator);
            Some(iterator)
        };
        let root_mark = crate::heap::root_values(&[]);
        let mut memo_cache = Vec::new();
        if instance.is_none() {
            if let Some(entries) = value::as_dict(memo) {
                let mut max_index: i64 = -1;
                for &(key, _) in entries {
                    if let Some(index) = memo_key_index(key) {
                        if index > max_index {
                            max_index = index;
                        }
                    }
                }
                if (0..=(1 << 20)).contains(&max_index) {
                    memo_cache.resize(max_index as usize + 1, None);
                    for &(key, item) in entries {
                        if let Some(index) = memo_key_index(key) {
                            if index >= 0 && (index as usize) < memo_cache.len() {
                                memo_cache[index as usize] = Some(item);
                            }
                        }
                    }
                }
            }
        }
        Ok(Decoder {
            input,
            frames: Vec::new(),
            stack: Vec::new(),
            marks: Vec::new(),
            memo,
            memo_cache,
            root_mark,
            instance,
            proto: 0,
            fix_imports,
            encoding,
            errors,
            buffers: buffer_iterator,
        })
    }

    fn read_byte(&mut self) -> Result<Option<u8>, ()> {
        loop {
            if let Some((data, pos)) = self.frames.last_mut() {
                let slice = data.as_slice();
                if *pos < slice.len() {
                    let byte = slice[*pos];
                    *pos += 1;
                    return Ok(Some(byte));
                }
                self.frames.pop();
                continue;
            }
            return self.input.read_byte();
        }
    }

    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, ()> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            if let Some((data, pos)) = self.frames.last_mut() {
                let slice = data.as_slice();
                let available = slice.len().saturating_sub(*pos);
                if available == 0 {
                    self.frames.pop();
                    continue;
                }
                let take = available.min(n - out.len());
                out.extend_from_slice(&slice[*pos..*pos + take]);
                *pos += take;
                continue;
            }
            let chunk = self.input.read_exact(n - out.len())?;
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    fn read_str(&mut self, n: usize) -> Result<i64, ()> {
        if let Some((data, pos)) = self.frames.last_mut() {
            let slice = data.as_slice();
            if slice.len().saturating_sub(*pos) >= n {
                let start = *pos;
                *pos = start + n;
                return Ok(wire_str(&slice[start..start + n]));
            }
        } else if let Input::Bytes { data, pos } = &mut self.input {
            if data.len().saturating_sub(*pos) >= n {
                let start = *pos;
                *pos = start + n;
                return Ok(wire_str(&data[start..start + n]));
            }
        }
        let bytes = self.read_exact(n)?;
        Ok(wire_str(&bytes))
    }

    fn read_line(&mut self) -> Result<Vec<u8>, ()> {
        let mut out = Vec::new();
        loop {
            if let Some((data, pos)) = self.frames.last_mut() {
                let slice_all = data.as_slice();
                let available = slice_all.len().saturating_sub(*pos);
                if available == 0 {
                    self.frames.pop();
                    continue;
                }
                let slice = &slice_all[*pos..];
                if let Some(index) = slice.iter().position(|&byte| byte == b'\n') {
                    let end = *pos + index + 1;
                    out.extend_from_slice(&slice_all[*pos..end]);
                    *pos = end;
                    return Ok(out);
                }
                out.extend_from_slice(slice);
                *pos = slice_all.len();
                continue;
            }
            if out.is_empty() {
                return self.input.read_line();
            }
            let rest = self.input.read_line()?;
            out.extend_from_slice(&rest);
            return Ok(out);
        }
    }

    fn fence(&self) -> usize {
        self.marks.last().copied().unwrap_or(0)
    }

    fn underflow<T>(&self) -> Result<T, ()> {
        let message = if self.marks.is_empty() {
            "unpickling stack underflow"
        } else {
            "unexpected MARK found"
        };
        fail(message)
    }

    fn push(&mut self, value: i64) {
        crate::heap::push_scoped_root(value);
        self.stack.push(value);
    }

    /// Re-synchronises the scoped-root stack with the decoder stack after an
    /// operation drops/replaces stack entries or interns temporary roots.
    fn sync_roots(&mut self) {
        crate::heap::release_roots(self.root_mark);
        if !self.stack.is_empty() {
            crate::heap::push_scoped_roots(&self.stack);
        }
    }

    fn pop(&mut self) -> Result<i64, ()> {
        if self.stack.len() <= self.fence() {
            return self.underflow();
        }
        match self.stack.pop() {
            Some(value) => Ok(value),
            None => self.underflow(),
        }
    }

    fn top(&self) -> Result<i64, ()> {
        if self.stack.len() <= self.fence() {
            return self.underflow();
        }
        match self.stack.last() {
            Some(value) => Ok(*value),
            None => self.underflow(),
        }
    }

    fn pop_mark(&mut self) -> Result<usize, ()> {
        match self.marks.pop() {
            Some(mark) => Ok(mark),
            None => fail("could not find MARK"),
        }
    }

    fn take_marked(&mut self) -> Result<Vec<i64>, ()> {
        let mark = self.pop_mark()?;
        if mark > self.stack.len() {
            return fail("could not find MARK");
        }
        Ok(self.stack.split_off(mark))
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], ()> {
        let mut array = [0u8; N];
        if let Some((data, pos)) = self.frames.last_mut() {
            let slice = data.as_slice();
            if slice.len().saturating_sub(*pos) >= N {
                let start = *pos;
                array.copy_from_slice(&slice[start..start + N]);
                *pos = start + N;
                return Ok(array);
            }
        } else if let Input::Bytes { data, pos } = &mut self.input {
            if data.len().saturating_sub(*pos) >= N {
                let start = *pos;
                array.copy_from_slice(&data[start..start + N]);
                *pos = start + N;
                return Ok(array);
            }
        }
        let bytes = self.read_exact(N)?;
        if bytes.len() != N {
            return truncated();
        }
        array.copy_from_slice(&bytes);
        Ok(array)
    }

    fn set_proto(&mut self, version: i64) {
        self.proto = version;
        if let Some(instance) = self.instance {
            let tagged = value::encode_int(version).unwrap_or(NONE);
            value::instance_setattr(instance, "proto".to_string(), tagged);
        }
    }

    fn decode_string_value(&self, bytes: Vec<u8>) -> Result<i64, ()> {
        if self.encoding == "bytes" {
            return Ok(value::bytes_new(bytes));
        }
        match crate::modules::codecs::decode_with(&bytes, &self.encoding, Some(&self.errors)) {
            Ok(text) => Ok(value::str_alloc(text)),
            Err(_) => Err(()),
        }
    }

    fn read_text_line(&mut self) -> Result<Vec<u8>, ()> {
        let mut line = self.read_line()?;
        if line.is_empty() {
            return truncated();
        }
        line.pop();
        Ok(line)
    }

    fn line_utf8(&mut self) -> Result<String, ()> {
        let body = self.read_text_line()?;
        match crate::modules::codecs::decode_with(&body, "utf-8", Some("strict")) {
            Ok(text) => Ok(text),
            Err(_) => Err(()),
        }
    }

    fn line_ascii(&mut self) -> Result<String, ()> {
        let body = self.read_text_line()?;
        match crate::modules::codecs::decode_with(&body, "ascii", Some("strict")) {
            Ok(text) => Ok(text),
            Err(_) => Err(()),
        }
    }

    fn find_class(&mut self, module: &str, name: &str) -> Result<i64, ()> {
        if let Some(instance) = self.instance {
            let module_value = value::str_alloc(module.to_string());
            let name_value = value::str_alloc(name.to_string());
            let roots = crate::heap::root_values(&[module_value, name_value]);
            let args = [module_value, name_value];
            let result = crate::core::methods::call(
                instance,
                b"find_class".as_ptr(),
                10,
                2,
                args.as_ptr(),
            );
            crate::heap::release_roots(roots);
            if crate::exc::pending() {
                return Err(());
            }
            return Ok(result);
        }
        let mapped = if self.proto < 3 && self.fix_imports {
            legacy_mapping(module, name)
        } else {
            pair(module, name)
        };
        resolve_global(&mapped.0, &mapped.1, self.proto)
    }

    fn persistent_load(&mut self, pid: i64) -> Result<i64, ()> {
        if let Some(instance) = self.instance {
            let args = [pid];
            let result = crate::core::methods::call(
                instance,
                b"persistent_load".as_ptr(),
                15,
                1,
                args.as_ptr(),
            );
            if crate::exc::pending() {
                return Err(());
            }
            return Ok(result);
        }
        pickle_unpickling_error("unsupported persistent id encountered");
        Err(())
    }

    fn memo_get(&mut self, index: i64) -> Result<i64, ()> {
        if self.instance.is_none() && index >= 0 {
            if let Some(Some(item)) = self.memo_cache.get(index as usize).copied() {
                return Ok(item);
            }
        }
        if let Some(entries) = value::as_dict(self.memo) {
            for &(key, item) in entries {
                if value::as_integer(key) == Some(index) {
                    return Ok(item);
                }
                if let Some(number) = value::as_bigint(key) {
                    if *number == BigInt::from(index) {
                        return Ok(item);
                    }
                }
            }
        }
        fail(&format!("Memo value not found at index {index}"))
    }

    fn memo_set(&mut self, index: i64, item: i64) -> Result<(), ()> {
        let key = value::encode_int(index)
            .unwrap_or_else(|| value::bigint_new(BigInt::from(index)));
        let roots = crate::heap::root_values(&[key, item]);
        crate::container::dict_set(self.memo, key, item);
        crate::heap::release_roots(roots);
        if crate::exc::pending() {
            return Err(());
        }
        if self.instance.is_none() && index >= 0 {
            let position = index as usize;
            if position == self.memo_cache.len() {
                self.memo_cache.push(Some(item));
            } else if position < self.memo_cache.len() {
                self.memo_cache[position] = Some(item);
            }
        }
        Ok(())
    }

    /// The index `MEMOIZE` assigns: the number of memoized objects, exactly
    /// like CPython's `len(memo)`. (Scanning the keys for their maximum made
    /// every memoization linear and `loads` quadratic.)
    fn next_memo_index(&self) -> i64 {
        value::as_dict(self.memo).map_or(0, |entries| entries.len() as i64)
    }

    fn ensure_copyreg(&mut self) -> Result<i64, ()> {
        if let Some(module_value) = crate::modules::registry_lookup("copyreg") {
            if module_value != NONE {
                crate::heap::push_scoped_root(module_value);
                return Ok(module_value);
            }
        }
        let name = value::str_alloc("copyreg".to_string());
        let roots = crate::heap::root_values(&[name]);
        let imported = crate::modules::builtins::import_from_core(std::slice::from_ref(&name));
        crate::heap::release_roots(roots);
        if crate::exc::pending() {
            return Err(());
        }
        crate::heap::push_scoped_root(imported);
        Ok(imported)
    }

    fn get_extension(&mut self, code: i64) -> Result<i64, ()> {
        if code <= 0 {
            return fail("EXT specifies code <= 0");
        }
        let module_value = self.ensure_copyreg()?;
        let cache = crate::core::methods::getattr(
            module_value,
            b"_extension_cache".as_ptr(),
            b"_extension_cache".len(),
        );
        if crate::exc::pending() {
            return Err(());
        }
        crate::heap::push_scoped_root(cache);
        if let Some(cached) = dict_int_lookup(cache, code) {
            crate::heap::push_scoped_root(cached);
            return Ok(cached);
        }
        let inverted = crate::core::methods::getattr(
            module_value,
            b"_inverted_registry".as_ptr(),
            b"_inverted_registry".len(),
        );
        if crate::exc::pending() {
            return Err(());
        }
        crate::heap::push_scoped_root(inverted);
        let Some(entry) = dict_int_lookup(inverted, code) else {
            return fail_msg(
                crate::exc::VALUE_ERROR,
                &format!("unregistered extension code {code}"),
            );
        };
        let pair = match value::as_tuple(entry) {
            Some(items) if items.len() == 2 => items,
            _ => {
                return fail_msg(
                    crate::exc::VALUE_ERROR,
                    &format!("_inverted_registry[{code}] isn't a 2-tuple of strings"),
                )
            }
        };
        let Some(module_name) = value::as_str(pair[0]) else {
            return fail_msg(
                crate::exc::VALUE_ERROR,
                &format!("_inverted_registry[{code}] isn't a 2-tuple of strings"),
            );
        };
        let Some(class_name) = value::as_str(pair[1]) else {
            return fail_msg(
                crate::exc::VALUE_ERROR,
                &format!("_inverted_registry[{code}] isn't a 2-tuple of strings"),
            );
        };
        let module_name = module_name.to_string();
        let class_name = class_name.to_string();
        let obj = self.find_class(&module_name, &class_name)?;
        crate::heap::push_scoped_root(obj);
        if value::as_dict(cache).is_some() {
            let key = value::bigint_new(BigInt::from(code));
            let roots = crate::heap::root_values(&[key, obj]);
            crate::container::dict_set(cache, key, obj);
            crate::heap::release_roots(roots);
            if crate::exc::pending() {
                return Err(());
            }
        }
        Ok(obj)
    }

    fn instantiate_value(&mut self, klass: i64, args: &[i64]) -> Result<i64, ()> {
        instantiate(klass, args)
    }

    fn build(&mut self, inst: i64, state: i64) -> Result<(), ()> {
        if let Some(setstate) = optional_attr(inst, "__setstate__")? {
            crate::heap::push_scoped_root(setstate);
            let _ = crate::builtins::call(setstate, 1, &state as *const i64);
            if crate::exc::pending() {
                return Err(());
            }
            return Ok(());
        }
        let mut payload = state;
        let mut slotstate = NONE;
        if let Some(items) = value::as_tuple(state) {
            if items.len() == 2 {
                payload = items[0];
                slotstate = items[1];
            }
        }
        if payload != NONE && truthy_checked(payload)? {
            let entries = match mapping_entries(payload)? {
                Some(entries) => entries,
                None => return fail("state is not a dictionary"),
            };
            for (key, item) in entries {
                if let Some(name) = value::as_str(key) {
                    value::instance_setattr(inst, name.to_string(), item);
                } else if let Some(dictionary) = value::instance_dict(inst) {
                    crate::container::dict_set(dictionary, key, item);
                    if crate::exc::pending() {
                        return Err(());
                    }
                } else {
                    return fail("state is not a dictionary");
                }
            }
        }
        if slotstate != NONE && truthy_checked(slotstate)? {
            let entries = match mapping_entries(slotstate)? {
                Some(entries) => entries,
                None => return fail("slot state is not a dictionary"),
            };
            for (key, item) in entries {
                let Some(name) = value::as_str(key) else {
                    let ty = value::type_name(key);
                    return fail_msg(
                        crate::exc::TYPE_ERROR,
                        &format!("attribute name must be string, not '{ty}'"),
                    );
                };
                crate::core::methods::setattr(inst, name.as_ptr(), name.len(), item);
                if crate::exc::pending() {
                    return Err(());
                }
            }
        }
        Ok(())
    }

    fn new_object(
        &mut self,
        cls: i64,
        args: i64,
        kwargs: i64,
        use_kwargs: bool,
    ) -> Result<i64, ()> {
        let op_name = if use_kwargs { "NEWOBJ_EX" } else { "NEWOBJ" };
        if value::as_class(cls).is_none() && value::builtin_type_class(cls).is_none() {
            let ty = value::type_name(cls);
            return fail(&format!(
                "{op_name} class argument must be a type, not {ty}"
            ));
        }
        let Some(arg_items) = value::as_tuple(args) else {
            let ty = value::type_name(args);
            return fail(&format!(
                "{op_name} args argument must be a tuple, not {ty}"
            ));
        };
        let kw_pairs = if use_kwargs {
            let Some(pairs) = value::as_dict(kwargs) else {
                let ty = value::type_name(kwargs);
                return fail(&format!(
                    "NEWOBJ_EX kwargs argument must be a dict, not {ty}"
                ));
            };
            pairs.to_vec()
        } else {
            Vec::new()
        };
        let new = crate::core::methods::getattr(cls, b"__new__".as_ptr(), 7);
        if crate::exc::pending() {
            if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
                crate::exc::clear();
                let name = value::builtin_type_name(cls)
                    .or_else(|| value::class_display_name(cls))
                    .unwrap_or("?");
                return fail(&format!("{op_name} class argument '{name}' doesn't have __new__"));
            }
            return Err(());
        }
        crate::heap::push_scoped_root(new);
        let mut call_args = Vec::with_capacity(arg_items.len() + 1);
        call_args.push(cls);
        call_args.extend_from_slice(arg_items);
        let args_roots = crate::heap::root_values(&call_args);
        let result = if use_kwargs && !kw_pairs.is_empty() {
            let mut kw_source = Vec::with_capacity(kw_pairs.len() * 2);
            for (key, item) in kw_pairs {
                kw_source.push(key);
                kw_source.push(item);
            }
            let kw_roots = crate::heap::root_values(&kw_source);
            let result = crate::core::builtins::call_kw(
                new,
                call_args.len(),
                call_args.as_ptr(),
                kw_source.len() / 2,
                kw_source.as_ptr(),
            );
            crate::heap::release_roots(kw_roots);
            result
        } else {
            crate::builtins::call(new, call_args.len(), call_args.as_ptr())
        };
        crate::heap::release_roots(args_roots);
        if crate::exc::pending() {
            return Err(());
        }
        Ok(result)
    }

    fn finish(&mut self) -> Result<Option<i64>, ()> {
        let opcode = match self.read_byte()? {
            Some(byte) => byte,
            None => {
                crate::exc::raise_with_message(crate::exc::EOF_ERROR, "Ran out of input");
                return Err(());
            }
        };
        match opcode {
            op::STOP => {
                let decoded = self.pop()?;
                return Ok(Some(decoded));
            }
            op::MARK => self.marks.push(self.stack.len()),
            op::POP => {
                if self.marks.last() == Some(&self.stack.len()) {
                    self.marks.pop();
                } else {
                    let _ = self.pop()?;
                }
                self.sync_roots();
            }
            op::POP_MARK => {
                let mark = self.pop_mark()?;
                if mark > self.stack.len() {
                    return fail("could not find MARK");
                }
                self.stack.truncate(mark);
                self.sync_roots();
            }
            op::DUP => {
                let top = self.top()?;
                self.push(top);
            }
            op::FLOAT => {
                let body = self.read_text_line()?;
                let bytes_value = value::bytes_new(body);
                crate::heap::push_scoped_root(bytes_value);
                let number = crate::core::builtins::to_float(bytes_value);
                if crate::exc::pending() {
                    return Err(());
                }
                self.push(number);
                self.sync_roots();
            }
            op::INT => {
                let line = self.read_line()?;
                if line == b"00\n" {
                    self.push(FALSE);
                } else if line == b"01\n" {
                    self.push(TRUE);
                } else {
                    let body = &line[..line.len() - 1];
                    let number = parse_bigint_line(body)?;
                    let value = value::bigint_new(number);
                    self.push(value);
                }
            }
            op::LONG => {
                let mut body = self.read_text_line()?;
                if body.last() == Some(&b'L') {
                    body.pop();
                }
                let number = parse_bigint_line(&body)?;
                let value = value::bigint_new(number);
                self.push(value);
            }
            op::BININT => {
                let bytes: [u8; 4] = self.take()?;
                let raw = i32::from_le_bytes(bytes) as i64;
                let item = value::encode_int(raw)
                    .unwrap_or_else(|| value::bigint_new(BigInt::from(raw)));
                self.push(item);
            }
            op::BININT1 => {
                let bytes: [u8; 1] = self.take()?;
                let item = value::encode_int(i64::from(bytes[0]))
                    .unwrap_or_else(|| value::bigint_new(BigInt::from(bytes[0])));
                self.push(item);
            }
            op::BININT2 => {
                let bytes: [u8; 2] = self.take()?;
                let raw = i64::from(u16::from_le_bytes(bytes));
                let item = value::encode_int(raw)
                    .unwrap_or_else(|| value::bigint_new(BigInt::from(raw)));
                self.push(item);
            }
            op::LONG1 => {
                let length_bytes: [u8; 1] = self.take()?;
                let length = length_bytes[0] as usize;
                let bytes = self.read_exact(length)?;
                let value = value::bigint_new(pickle_legacy_bigint(&bytes));
                self.push(value);
            }
            op::LONG4 => {
                let length_bytes: [u8; 4] = self.take()?;
                let length = i32::from_le_bytes(length_bytes);
                if length < 0 {
                    return fail("LONG pickle has negative byte count");
                }
                let bytes = self.read_exact(length as usize)?;
                let value = value::bigint_new(pickle_legacy_bigint(&bytes));
                self.push(value);
            }
            op::BINFLOAT => {
                let bytes: [u8; 8] = self.take()?;
                let number = value::float_new(f64::from_be_bytes(bytes));
                self.push(number);
            }
            op::NONE => self.push(NONE),
            op::NEWTRUE => self.push(TRUE),
            op::NEWFALSE => self.push(FALSE),
            op::STRING => {
                let line = self.read_line()?;
                let body = &line[..line.len() - 1];
                if body.len() < 2
                    || body[0] != body[body.len() - 1]
                    || (body[0] != b'\'' && body[0] != b'"')
                {
                    return fail("the STRING opcode argument must be quoted");
                }
                let inner = &body[1..body.len() - 1];
                let input_bytes = value::bytes_new(inner.to_vec());
                crate::heap::push_scoped_root(input_bytes);
                let result =
                    crate::modules::codecs::call("escape_decode", &[input_bytes]);
                if crate::exc::pending() {
                    return Err(());
                }
                let decoded = match value::as_tuple(result)
                    .and_then(|items| items.first().copied())
                    .and_then(value::as_bytes)
                {
                    Some(bytes) => bytes.to_vec(),
                    None => return fail("invalid STRING escape"),
                };
                let value = self.decode_string_value(decoded)?;
                self.push(value);
                self.sync_roots();
            }
            op::BINSTRING => {
                let length_bytes: [u8; 4] = self.take()?;
                let length = i32::from_le_bytes(length_bytes);
                if length < 0 {
                    return fail("BINSTRING pickle has negative byte count");
                }
                let bytes = self.read_exact(length as usize)?;
                let value = self.decode_string_value(bytes)?;
                self.push(value);
            }
            op::SHORT_BINSTRING => {
                let length_bytes: [u8; 1] = self.take()?;
                let length = length_bytes[0] as usize;
                let bytes = self.read_exact(length)?;
                let value = self.decode_string_value(bytes)?;
                self.push(value);
            }
            op::UNICODE => {
                let body = self.read_text_line()?;
                match crate::modules::codecs::decode_with(&body, "raw_unicode_escape", None) {
                    Ok(text) => {
                        let value = value::str_alloc(text);
                        self.push(value);
                    }
                    Err(_) => return Err(()),
                }
            }
            op::BINUNICODE => {
                let length_bytes: [u8; 4] = self.take()?;
                let length = u32::from_le_bytes(length_bytes) as usize;
                let value = self.read_str(length)?;
                self.push(value);
            }
            op::SHORT_BINUNICODE => {
                let length_bytes: [u8; 1] = self.take()?;
                let length = length_bytes[0] as usize;
                let value = self.read_str(length)?;
                self.push(value);
            }
            op::BINUNICODE8 => {
                let length_bytes: [u8; 8] = self.take()?;
                let length = u64::from_le_bytes(length_bytes);
                if length > i64::MAX as u64 {
                    return fail("BINUNICODE8 exceeds system's maximum size");
                }
                let value = self.read_str(length as usize)?;
                self.push(value);
            }
            op::BINBYTES => {
                let length_bytes: [u8; 4] = self.take()?;
                let length = u32::from_le_bytes(length_bytes) as usize;
                let bytes = self.read_exact(length)?;
                let value = value::bytes_new(bytes);
                self.push(value);
            }
            op::SHORT_BINBYTES => {
                let length_bytes: [u8; 1] = self.take()?;
                let length = length_bytes[0] as usize;
                let bytes = self.read_exact(length)?;
                let value = value::bytes_new(bytes);
                self.push(value);
            }
            op::BINBYTES8 => {
                let length_bytes: [u8; 8] = self.take()?;
                let length = u64::from_le_bytes(length_bytes);
                if length > i64::MAX as u64 {
                    return fail("BINBYTES8 exceeds system's maximum size");
                }
                let bytes = self.read_exact(length as usize)?;
                let value = value::bytes_new(bytes);
                self.push(value);
            }
            op::BYTEARRAY8 => {
                let length_bytes: [u8; 8] = self.take()?;
                let length = u64::from_le_bytes(length_bytes);
                if length > i64::MAX as u64 {
                    return fail("BYTEARRAY8 exceeds system's maximum size");
                }
                let bytes = self.read_exact(length as usize)?;
                let value = value::bytearray_new(bytes);
                self.push(value);
            }
            op::NEXT_BUFFER => {
                let Some(iterator) = self.buffers else {
                    return fail(
                        "pickle stream refers to out-of-band data but no *buffers* argument was given",
                    );
                };
                let mut item = NONE;
                let status = crate::iter::iter_next(iterator, &mut item);
                if crate::exc::pending() {
                    return Err(());
                }
                if status == 0 {
                    return fail("not enough out-of-band buffers");
                }
                self.push(item);
            }
            op::READONLY_BUFFER => {
                let top = self.top()?;
                let view = value::memoryview_abi(top);
                if crate::exc::pending() {
                    return Err(());
                }
                crate::heap::push_scoped_root(view);
                if let Some(state) = value::as_memoryview(view) {
                    if !state.readonly && !state.released {
                        let readonly = value::memoryview_readonly_copy(state);
                        crate::heap::push_scoped_root(readonly);
                        if let Some(slot) = self.stack.last_mut() {
                            *slot = readonly;
                        }
                    }
                }
                self.sync_roots();
            }
            op::EMPTY_TUPLE => {
                let tuple = value::tuple_new(Vec::new());
                self.push(tuple);
            }
            op::TUPLE1 | op::TUPLE2 | op::TUPLE3 => {
                let count = match opcode {
                    op::TUPLE1 => 1usize,
                    op::TUPLE2 => 2usize,
                    _ => 3usize,
                };
                let fence = self.fence();
                if self.stack.len() < fence.saturating_add(count) {
                    return self.underflow();
                }
                let items = self.stack.split_off(self.stack.len() - count);
                let tuple = value::tuple_new(items);
                self.push(tuple);
                self.sync_roots();
            }
            op::TUPLE => {
                let items = self.take_marked()?;
                let tuple = value::tuple_new(items);
                self.push(tuple);
                self.sync_roots();
            }
            op::EMPTY_LIST => {
                let list = value::list_new(Vec::new());
                self.push(list);
            }
            op::LIST => {
                let items = self.take_marked()?;
                let list = value::list_new(items);
                self.push(list);
                self.sync_roots();
            }
            op::EMPTY_DICT => {
                let dict = value::dict_new(Vec::new());
                self.push(dict);
            }
            op::DICT => {
                let items = self.take_marked()?;
                if items.len() % 2 != 0 {
                    return fail("odd number of items for DICT");
                }
                let dict = value::dict_new(Vec::new());
                crate::heap::push_scoped_root(dict);
                let mut index = 0usize;
                while index < items.len() {
                    crate::container::dict_set(dict, items[index], items[index + 1]);
                    if crate::exc::pending() {
                        return Err(());
                    }
                    index += 2;
                }
                self.push(dict);
                self.sync_roots();
            }
            op::EMPTY_SET => {
                let set = value::set_new(Vec::new());
                self.push(set);
            }
            op::FROZENSET => {
                let items = self.take_marked()?;
                let argc = items.len();
                let frozen = crate::container::frozenset_new(argc, items.as_ptr());
                if crate::exc::pending() {
                    return Err(());
                }
                self.push(frozen);
                self.sync_roots();
            }
            op::ADDITEMS => {
                let mark = self.pop_mark()?;
                if mark > self.stack.len() || mark <= self.fence() {
                    return self.underflow();
                }
                let container = self.stack[mark - 1];
                let items = self.stack.split_off(mark);
                if value::is_plain_set(container) {
                    for item in items {
                        let _ = crate::container::set_add(container, item);
                        if crate::exc::pending() {
                            return Err(());
                        }
                    }
                } else {
                    let add = crate::core::methods::getattr(container, b"add".as_ptr(), 3);
                    if crate::exc::pending() {
                        return Err(());
                    }
                    crate::heap::push_scoped_root(add);
                    for item in items {
                        let _ = crate::builtins::call(add, 1, &item as *const i64);
                        if crate::exc::pending() {
                            return Err(());
                        }
                    }
                }
                self.sync_roots();
            }
            op::APPEND => {
                let item = self.pop()?;
                let container = self.top()?;
                if value::as_instance(container).is_none() && value::as_list(container).is_some() {
                    let _ = crate::container::list_append(container, item);
                    if crate::exc::pending() {
                        return Err(());
                    }
                } else {
                    let append = crate::core::methods::getattr(container, b"append".as_ptr(), 6);
                    if crate::exc::pending() {
                        return Err(());
                    }
                    crate::heap::push_scoped_root(append);
                    let _ = crate::builtins::call(append, 1, &item as *const i64);
                    if crate::exc::pending() {
                        return Err(());
                    }
                }
                self.sync_roots();
            }
            op::APPENDS => {
                let mark = self.pop_mark()?;
                if mark > self.stack.len() || mark <= self.fence() {
                    return self.underflow();
                }
                let container = self.stack[mark - 1];
                let items = self.stack.split_off(mark);
                if !items.is_empty() {
                    if value::as_instance(container).is_none()
                        && value::as_list(container).is_some()
                    {
                        if let Some(mut list) = value::list_items_mut(container) {
                            list.extend_from_slice(&items);
                            for &item in &items {
                                crate::heap::write_barrier_edge(container, item);
                            }
                        } else {
                            for item in items {
                                let _ = crate::container::list_append(container, item);
                                if crate::exc::pending() {
                                    return Err(());
                                }
                            }
                        }
                    } else {
                        let extend =
                            crate::core::methods::getattr(container, b"extend".as_ptr(), 6);
                        if crate::exc::pending() {
                            if crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64 {
                                crate::exc::clear();
                                let append = crate::core::methods::getattr(
                                    container,
                                    b"append".as_ptr(),
                                    6,
                                );
                                if crate::exc::pending() {
                                    return Err(());
                                }
                                crate::heap::push_scoped_root(append);
                                for item in items {
                                    let _ =
                                        crate::builtins::call(append, 1, &item as *const i64);
                                    if crate::exc::pending() {
                                        return Err(());
                                    }
                                }
                            } else {
                                return Err(());
                            }
                        } else {
                            crate::heap::push_scoped_root(extend);
                            let list_value = value::list_new(items);
                            crate::heap::push_scoped_root(list_value);
                            let args = [list_value];
                            let _ = crate::builtins::call(extend, 1, args.as_ptr());
                            if crate::exc::pending() {
                                return Err(());
                            }
                        }
                    }
                }
                self.sync_roots();
            }
            op::SETITEM => {
                let item = self.pop()?;
                let key = self.pop()?;
                let container = self.top()?;
                let _ = crate::container::subscript_set(container, key, item);
                if crate::exc::pending() {
                    return Err(());
                }
                self.sync_roots();
            }
            op::SETITEMS => {
                let mark = self.pop_mark()?;
                if mark > self.stack.len() || mark <= self.fence() {
                    return self.underflow();
                }
                let length = self.stack.len();
                if !(length - mark).is_multiple_of(2) {
                    return fail("odd number of items for SETITEMS");
                }
                let container = self.stack[mark - 1];
                let plain_dict = value::as_instance(container).is_none()
                    && value::dict_data(container).is_some();
                let mut index = mark;
                while index < length {
                    let key = self.stack[index];
                    let item = self.stack[index + 1];
                    if plain_dict {
                        let _ = crate::container::dict_set(container, key, item);
                        if crate::modules::testinternalcapi::is_builtins_namespace(container) {
                            crate::modules::testinternalcapi::note_rare_builtin_dict();
                        }
                    } else {
                        let _ = crate::container::subscript_set(container, key, item);
                    }
                    if crate::exc::pending() {
                        return Err(());
                    }
                    index += 2;
                }
                self.stack.truncate(mark);
                self.sync_roots();
            }
            op::OBJ => {
                let mark = self.pop_mark()?;
                if mark > self.stack.len() {
                    return self.underflow();
                }
                let items = self.stack.split_off(mark);
                if items.is_empty() {
                    return self.underflow();
                }
                let klass = items[0];
                let result = self.instantiate_value(klass, &items[1..])?;
                self.push(result);
                self.sync_roots();
            }
            op::INST => {
                let mark = self.pop_mark()?;
                let module = self.line_ascii()?;
                let name = self.line_ascii()?;
                let klass = self.find_class(&module, &name)?;
                crate::heap::push_scoped_root(klass);
                if mark > self.stack.len() {
                    return self.underflow();
                }
                let items = self.stack.split_off(mark);
                let result = self.instantiate_value(klass, &items)?;
                self.push(result);
                self.sync_roots();
            }
            op::NEWOBJ => {
                let args = self.pop()?;
                let cls = self.pop()?;
                let result = self.new_object(cls, args, NONE, false)?;
                self.push(result);
                self.sync_roots();
            }
            op::NEWOBJ_EX => {
                let kwargs = self.pop()?;
                let args = self.pop()?;
                let cls = self.pop()?;
                let result = self.new_object(cls, args, kwargs, true)?;
                self.push(result);
                self.sync_roots();
            }
            op::REDUCE => {
                let args = self.pop()?;
                let callable = self.pop()?;
                let Some(arguments) = value::as_tuple(args) else {
                    return fail_msg(
                        crate::exc::TYPE_ERROR,
                        "argument list must be a tuple",
                    );
                };
                let result = crate::builtins::call(
                    callable,
                    arguments.len(),
                    if arguments.is_empty() {
                        std::ptr::null()
                    } else {
                        arguments.as_ptr()
                    },
                );
                if crate::exc::pending() {
                    return Err(());
                }
                self.push(result);
                self.sync_roots();
            }
            op::BUILD => {
                let state = self.pop()?;
                let inst = self.top()?;
                self.build(inst, state)?;
                self.sync_roots();
            }
            op::GLOBAL => {
                let module = self.line_utf8()?;
                let name = self.line_utf8()?;
                let klass = self.find_class(&module, &name)?;
                self.push(klass);
            }
            op::STACK_GLOBAL => {
                let name_value = self.pop()?;
                let module_value = self.pop()?;
                if value::plain_str_data(module_value).is_none()
                    || value::plain_str_data(name_value).is_none()
                {
                    return fail("STACK_GLOBAL requires str");
                }
                let module = value::as_str(module_value).unwrap_or("").to_string();
                let name = value::as_str(name_value).unwrap_or("").to_string();
                let klass = self.find_class(&module, &name)?;
                self.push(klass);
                self.sync_roots();
            }
            op::EXT1 => {
                let bytes: [u8; 1] = self.take()?;
                let code = i64::from(bytes[0]);
                let result = self.get_extension(code)?;
                self.push(result);
                self.sync_roots();
            }
            op::EXT2 => {
                let bytes: [u8; 2] = self.take()?;
                let code = i64::from(u16::from_le_bytes(bytes));
                let result = self.get_extension(code)?;
                self.push(result);
                self.sync_roots();
            }
            op::EXT4 => {
                let bytes: [u8; 4] = self.take()?;
                let code = i64::from(i32::from_le_bytes(bytes));
                let result = self.get_extension(code)?;
                self.push(result);
                self.sync_roots();
            }
            op::PERSID => {
                let line = self.read_line()?;
                let body = &line[..line.len() - 1];
                if !body.is_ascii() {
                    return fail("persistent IDs in protocol 0 must be ASCII strings");
                }
                let pid_text = String::from_utf8_lossy(body).into_owned();
                let pid = value::str_alloc(pid_text);
                crate::heap::push_scoped_root(pid);
                let result = self.persistent_load(pid)?;
                self.push(result);
                self.sync_roots();
            }
            op::BINPERSID => {
                let pid = self.pop()?;
                let result = self.persistent_load(pid)?;
                self.push(result);
                self.sync_roots();
            }
            op::PROTO => {
                let bytes: [u8; 1] = self.take()?;
                let version = i64::from(bytes[0]);
                if version > PICKLE_HIGHEST_PROTOCOL {
                    return fail_msg(
                        crate::exc::VALUE_ERROR,
                        &format!("unsupported pickle protocol: {version}"),
                    );
                }
                self.set_proto(version);
            }
            op::FRAME => {
                let bytes: [u8; 8] = self.take()?;
                let length = u64::from_le_bytes(bytes);
                if length > i64::MAX as u64 {
                    return fail_msg(
                        crate::exc::OVERFLOW_ERROR,
                        "FRAME length exceeds system's maximum of 9223372036854775807 bytes",
                    );
                }
                let n = length as usize;
                let frames_empty = self.frames.is_empty();
                let borrowed: Option<&'a [u8]> = match &mut self.input {
                    Input::Bytes { data, pos }
                        if frames_empty && n <= data.len().saturating_sub(*pos) =>
                    {
                        let start = *pos;
                        *pos = start + n;
                        let all: &'a [u8] = data;
                        Some(&all[start..start + n])
                    }
                    _ => None,
                };
                let frame = match borrowed {
                    Some(slice) => FrameData::Borrowed(slice),
                    None => FrameData::Owned(self.read_exact(n)?),
                };
                self.frames.push((frame, 0));
            }
            op::GET => {
                let body = self.read_text_line()?;
                let index = parse_index_line(&body)?;
                let item = self.memo_get(index)?;
                self.push(item);
            }
            op::BINGET => {
                let bytes: [u8; 1] = self.take()?;
                let index = i64::from(bytes[0]);
                let item = self.memo_get(index)?;
                self.push(item);
            }
            op::LONG_BINGET => {
                let bytes: [u8; 4] = self.take()?;
                let index = i64::from(u32::from_le_bytes(bytes));
                let item = self.memo_get(index)?;
                self.push(item);
            }
            op::PUT => {
                let body = self.read_text_line()?;
                let _ = self.top()?;
                let index = parse_index_line(&body)?;
                if index < 0 {
                    return fail_msg(crate::exc::VALUE_ERROR, "negative PUT argument");
                }
                let item = self.top()?;
                self.memo_set(index, item)?;
            }
            op::BINPUT => {
                let bytes: [u8; 1] = self.take()?;
                let index = i64::from(bytes[0]);
                let item = self.top()?;
                self.memo_set(index, item)?;
            }
            op::LONG_BINPUT => {
                let bytes: [u8; 4] = self.take()?;
                let index = i64::from(u32::from_le_bytes(bytes));
                let item = self.top()?;
                self.memo_set(index, item)?;
            }
            op::MEMOIZE => {
                let item = self.top()?;
                let index = self.next_memo_index();
                self.memo_set(index, item)?;
            }
            _ => {
                let message = if (0x20..=0x7e).contains(&opcode)
                    && opcode != b'\''
                    && opcode != b'\\'
                {
                    format!("invalid load key, '{}'.", opcode as char)
                } else {
                    format!("invalid load key, '\\x{:02x}'.", opcode)
                };
                return fail(&message);
            }
        }
        Ok(None)
    }

    fn run(&mut self) -> Result<i64, ()> {
        loop {
            if let Some(decoded) = self.finish()? {
                return Ok(decoded);
            }
        }
    }
}

fn decode_loaded(
    input: Input<'_>,
    fix_imports: bool,
    encoding: String,
    errors: String,
    buffers: i64,
    marker: usize,
) -> i64 {
    if buffers != NONE {
        crate::heap::push_scoped_root(buffers);
    }
    let memo = value::dict_new(Vec::new());
    crate::heap::push_scoped_root(memo);
    let result = match Decoder::new(
        input,
        memo,
        None,
        fix_imports,
        encoding,
        errors,
        buffers,
    )
    .and_then(|mut decoder| decoder.run())
    {
        Ok(decoded) => decoded,
        Err(()) => NONE,
    };
    crate::heap::release_roots(marker);
    result
}

pub(super) fn loads_bytes(
    data: &[u8],
    fix_imports: bool,
    encoding: &str,
    errors: &str,
    buffers: i64,
) -> i64 {
    let marker = crate::heap::root_values(&[]);
    decode_loaded(
        Input::bytes(data),
        fix_imports,
        encoding.to_string(),
        errors.to_string(),
        buffers,
        marker,
    )
}

pub(super) fn load_file(
    file: i64,
    fix_imports: bool,
    encoding: &str,
    errors: &str,
    buffers: i64,
) -> i64 {
    let marker = crate::heap::root_values(&[file]);
    if validate_file_attributes(file).is_err() {
        crate::heap::release_roots(marker);
        return NONE;
    }
    let input = match Input::file(file) {
        Ok(input) => input,
        Err(()) => {
            crate::heap::release_roots(marker);
            return NONE;
        }
    };
    decode_loaded(
        input,
        fix_imports,
        encoding.to_string(),
        errors.to_string(),
        buffers,
        marker,
    )
}

fn init_option(args: &[i64], keywords: &[(String, i64)], name: &str, pos: usize) -> Option<i64> {
    if let Some((_, item)) = keywords.iter().find(|(key, _)| key == name) {
        return Some(*item);
    }
    args.get(pos).copied()
}

pub(super) fn unpickler_init(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "Unpickler.__init__() missing self",
        );
    };
    if value::as_instance(instance).is_none() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "descriptor '__init__' requires an 'Unpickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    }
    let Some(file) = args.get(1).copied() else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "Unpickler.__init__() missing required argument 'file' (pos 1)",
        );
    };
    let marker = crate::heap::root_values(&[instance, file]);
    for &item in args.iter().skip(2) {
        crate::heap::push_scoped_root(item);
    }
    for (_, item) in keywords {
        crate::heap::push_scoped_root(*item);
    }
    if validate_file_attributes(file).is_err() {
        crate::heap::release_roots(marker);
        return NONE;
    }
    let fix_imports = init_option(args, keywords, "fix_imports", 2).unwrap_or(TRUE);
    crate::heap::push_scoped_root(fix_imports);
    let encoding = match init_option(args, keywords, "encoding", 3) {
        Some(item) if item != NONE => {
            if value::as_str(item).is_none() {
                let ty = value::type_name(item);
                crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!("encoding must be str or None, not {ty}"),
                );
                crate::heap::release_roots(marker);
                return NONE;
            }
            item
        }
        _ => value::str_alloc("ASCII".to_string()),
    };
    crate::heap::push_scoped_root(encoding);
    let errors = match init_option(args, keywords, "errors", 4) {
        Some(item) if item != NONE => {
            if value::as_str(item).is_none() {
                let ty = value::type_name(item);
                crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!("errors must be str or None, not {ty}"),
                );
                crate::heap::release_roots(marker);
                return NONE;
            }
            item
        }
        _ => value::str_alloc("strict".to_string()),
    };
    crate::heap::push_scoped_root(errors);
    let buffers = match init_option(args, keywords, "buffers", 5) {
        Some(item) => item,
        None => value::tuple_new(Vec::new()),
    };
    crate::heap::push_scoped_root(buffers);
    if buffers != NONE {
        let _ = crate::iter::iter_new(buffers);
        if crate::exc::pending() {
            crate::heap::release_roots(marker);
            return NONE;
        }
    }
    let memo = value::dict_new(Vec::new());
    crate::heap::push_scoped_root(memo);
    let proto = value::encode_int(0).unwrap_or(NONE);
    crate::heap::push_scoped_root(proto);
    value::instance_setattr(instance, "file".to_string(), file);
    value::instance_setattr(instance, "fix_imports".to_string(), fix_imports);
    value::instance_setattr(instance, "encoding".to_string(), encoding);
    value::instance_setattr(instance, "errors".to_string(), errors);
    value::instance_setattr(instance, "buffers".to_string(), buffers);
    value::instance_setattr(instance, "memo".to_string(), memo);
    value::instance_setattr(instance, "proto".to_string(), proto);
    crate::heap::release_roots(marker);
    NONE
}

pub(super) fn unpickler_load(instance: i64) -> i64 {
    let Some(state) = value::as_instance(instance) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "descriptor 'load' requires an 'Unpickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    };
    let class_name = value::class_display_name(state.class).unwrap_or("Unpickler");
    let Some(file) = value::instance_attr(instance, "file") else {
        return pickle_unpickling_error(&format!(
            "Unpickler.__init__() was not called by {class_name}.__init__()"
        ));
    };
    let marker = crate::heap::root_values(&[instance, file]);
    crate::heap::push_scoped_root(instance);
    let fix_imports = match value::instance_attr(instance, "fix_imports") {
        Some(item) => match truthy_checked(item) {
            Ok(flag) => flag,
            Err(()) => {
                crate::heap::release_roots(marker);
                return NONE;
            }
        },
        None => true,
    };
    let encoding = match value::instance_attr(instance, "encoding") {
        Some(item) if item != NONE => match value::as_str(item) {
            Some(text) => text.to_string(),
            None => {
                let ty = value::type_name(item);
                crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!("encoding must be str or None, not {ty}"),
                );
                crate::heap::release_roots(marker);
                return NONE;
            }
        },
        _ => "ASCII".to_string(),
    };
    let errors = match value::instance_attr(instance, "errors") {
        Some(item) if item != NONE => match value::as_str(item) {
            Some(text) => text.to_string(),
            None => {
                let ty = value::type_name(item);
                crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!("errors must be str or None, not {ty}"),
                );
                crate::heap::release_roots(marker);
                return NONE;
            }
        },
        _ => "strict".to_string(),
    };
    let buffers = value::instance_attr(instance, "buffers").unwrap_or(NONE);
    if buffers != NONE {
        crate::heap::push_scoped_root(buffers);
    }
    let memo = match value::instance_attr(instance, "memo") {
        Some(item) if value::as_dict(item).is_some() => item,
        _ => {
            let created = value::dict_new(Vec::new());
            crate::heap::push_scoped_root(created);
            value::instance_setattr(instance, "memo".to_string(), created);
            created
        }
    };
    crate::heap::push_scoped_root(memo);
    let proto = value::encode_int(0).unwrap_or(NONE);
    value::instance_setattr(instance, "proto".to_string(), proto);
    let input = match Input::file(file) {
        Ok(input) => input,
        Err(()) => {
            crate::heap::release_roots(marker);
            return NONE;
        }
    };
    let result = match Decoder::new(
        input,
        memo,
        Some(instance),
        fix_imports,
        encoding,
        errors,
        buffers,
    )
    .and_then(|mut decoder| decoder.run())
    {
        Ok(decoded) => decoded,
        Err(()) => NONE,
    };
    crate::heap::release_roots(marker);
    result
}

pub(super) fn unpickler_find_class(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "Unpickler.find_class() missing self",
        );
    };
    if value::as_instance(instance).is_none() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "descriptor 'find_class' requires an 'Unpickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    }
    let Some(module_arg) = args.get(1).copied() else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "find_class() missing required argument 'module' (pos 1)",
        );
    };
    let Some(name_arg) = args.get(2).copied() else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "find_class() missing required argument 'name' (pos 2)",
        );
    };
    let Some(module_text) = value::as_str(module_arg) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "find_class() argument 'module' must be str, not {}",
                value::type_name(module_arg)
            ),
        );
    };
    let Some(name_text) = value::as_str(name_arg) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "find_class() argument 'name' must be str, not {}",
                value::type_name(name_arg)
            ),
        );
    };
    let module = module_text.to_string();
    let name = name_text.to_string();
    let marker = crate::heap::root_values(&[instance]);
    let proto = value::instance_attr(instance, "proto")
        .and_then(value::as_integer)
        .unwrap_or(0);
    let fix_imports = match value::instance_attr(instance, "fix_imports") {
        Some(item) => match truthy_checked(item) {
            Ok(flag) => flag,
            Err(()) => {
                crate::heap::release_roots(marker);
                return NONE;
            }
        },
        None => false,
    };
    let mapped = if proto < 3 && fix_imports {
        legacy_mapping(&module, &name)
    } else {
        (module, name)
    };
    let result = match resolve_global(&mapped.0, &mapped.1, proto) {
        Ok(resolved) => resolved,
        Err(()) => {
            crate::heap::release_roots(marker);
            return NONE;
        }
    };
    crate::heap::release_roots(marker);
    result
}

pub(super) fn unpickler_persistent_load(_args: &[i64]) -> i64 {
    pickle_unpickling_error("unsupported persistent id encountered")
}
