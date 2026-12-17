use super::ModuleDef;
use super::*;
use crate::core::globals;
use crate::modules::_thread::{
    argument_sequence, callable_argument, default_process_counter, maxsize_argument, optional,
    thread_name,
};

pub(crate) mod semlock;
mod specs;

/// Exception classes `multiprocessing` re-exports from its context module.
///
/// CPython defines them in `multiprocessing/context.py` and copies them into
/// the package namespace with `globals().update(...)`; `connection.py` and
/// `pool.py` import them from the package itself.
const MULTIPROCESSING_EXCEPTIONS: [&str; 4] = [
    "ProcessError",
    "BufferTooShort",
    "TimeoutError",
    "AuthenticationError",
];

/// Materialises one of [`MULTIPROCESSING_EXCEPTIONS`].
///
/// The class the compiled package or context module already bound wins, so
/// `multiprocessing.X is multiprocessing.context.X` and `except` clauses keep
/// matching even when the package initializer has run. Before either module
/// binds the name (an early read during package initialization), a native
/// class derived from `ProcessError` stands in and is cached for stable
/// identity.
fn multiprocessing_exception(name: &str) -> i64 {
    if let Some(bound) = globals::lookup("multiprocessing", name) {
        return bound;
    }
    if let Some(bound) = globals::lookup("multiprocessing.context", name) {
        return bound;
    }
    let key = format!("multiprocessing.exception.{name}");
    if let Some(class) = globals::registry_get(&key) {
        return class;
    }
    let base = if name == "ProcessError" {
        exc::exception_class(exc::EXCEPTION)
    } else {
        multiprocessing_exception("ProcessError")
    };
    let class = value::class_new(name.to_string(), base, Vec::new());
    if class != NONE {
        globals::registry_set(&key, class);
    }
    class
}

/// The package's exception constants (see [`MULTIPROCESSING_EXCEPTIONS`]).
fn multiprocessing_constant(module: &str, name: &str) -> Option<i64> {
    if module == "_multiprocessing" && name == "SemLock" {
        return Some(semlock::semlock_class());
    }
    if !matches!(module, "multiprocessing" | "_multiprocessing")
        || !MULTIPROCESSING_EXCEPTIONS.contains(&name)
    {
        return None;
    }
    Some(multiprocessing_exception(name))
}

/// Parses a descriptor argument as a C `int`, mirroring `os`'s checks.
fn descriptor_argument(function: &str, argument: i64) -> Result<libc::c_int, i64> {
    let Some(fd) = value::as_integer(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument 1 must be int, not {}",
                value::type_name(argument)
            ),
        ));
    };
    libc::c_int::try_from(fd).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// Raises `OSError` for a failed descriptor operation in CPython's
/// `[Errno N] detail` form.
#[cfg(unix)]
fn raise_descriptor_error(error: std::io::Error) -> i64 {
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    match error.raw_os_error() {
        Some(code) => exc::raise_with_message(OS_ERROR, &format!("[Errno {code}] {detail}")),
        None => exc::raise_with_message(OS_ERROR, detail),
    }
}

/// `_multiprocessing.send(fd, buf)`: writes the bytes-like payload and returns
/// the number of bytes written.
///
/// CPython declares this helper only on Windows, where `Connection` binds it
/// inside `if _winapi:`. The vendored `connection.py` names it while compiling
/// on every platform, so the POSIX runtime serves the equivalent descriptor
/// write. A short write is retried, as the Python-side `_send` loop would be.
fn multiprocessing_send(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "send() missing required argument 'fd'");
    };
    let fd = match descriptor_argument("send", argument) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let Some(&data_argument) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "send() missing required argument 'buf'");
    };
    let Some(data) = value::as_bytes(data_argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name(data_argument)
            ),
        );
    };
    if data.is_empty() {
        return encode_int(0);
    }
    #[cfg(unix)]
    {
        let mut written = 0usize;
        while written < data.len() {
            // SAFETY: the slice remains valid for `data.len() - written`
            // bytes and the kernel validates the descriptor.
            let result = unsafe {
                libc::write(
                    fd,
                    data[written..].as_ptr() as *const libc::c_void,
                    (data.len() - written) as libc::size_t,
                )
            };
            if result < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return raise_descriptor_error(error);
            }
            if result == 0 {
                break;
            }
            written += result as usize;
        }
        encode_int(written as i64)
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "send is not supported on this platform")
    }
}

/// `_multiprocessing.recv(fd, size)`: reads up to `size` bytes and returns
/// them as `bytes` (`b""` at end of file), mirroring `os.read`.
fn multiprocessing_recv(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "recv() missing required argument 'fd'");
    };
    let fd = match descriptor_argument("recv", argument) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let Some(&size_argument) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "recv() missing required argument 'size'");
    };
    let Some(size) = value::as_integer(size_argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(size_argument)
            ),
        );
    };
    if size < 0 {
        return exc::raise_with_message(OS_ERROR, "[Errno 22] Invalid argument");
    }
    let length = usize::try_from(size).unwrap_or(usize::MAX);
    if length == 0 {
        return value::bytes_new(Vec::new());
    }
    let mut buffer = Vec::new();
    if buffer.try_reserve_exact(length).is_err() {
        return exc::raise_with_message(exc::MEMORY_ERROR, "recv: out of memory");
    }
    buffer.resize(length, 0);
    #[cfg(unix)]
    {
        loop {
            // SAFETY: the buffer is allocated for `length` bytes and the
            // kernel validates the descriptor.
            let result = unsafe {
                libc::read(
                    fd,
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    length as libc::size_t,
                )
            };
            if result < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return raise_descriptor_error(error);
            }
            buffer.truncate(result as usize);
            return value::bytes_new(buffer);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (fd, buffer);
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "recv is not supported on this platform")
    }
}

/// `_multiprocessing.sem_unlink(name)`: removes a named POSIX semaphore.
///
/// `multiprocessing.resource_tracker` uses it for its `"semaphore"` cleanup
/// entry, so a failure is reported as `OSError` exactly like the C helper.
fn multiprocessing_sem_unlink(args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "_multiprocessing.sem_unlink() takes exactly one argument ({} given)",
                args.len()
            ),
        );
    }
    let argument = args[0];
    let Some(name) = value::as_str(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "sem_unlink() argument must be str, not {}",
                value::type_name(argument)
            ),
        );
    };
    let Ok(path) = CString::new(name) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null character");
    };
    #[cfg(unix)]
    {
        // SAFETY: `path` is a valid NUL-terminated C string.
        if unsafe { libc::sem_unlink(path.as_ptr()) } != 0 {
            return semlock::raise_os_error(std::io::Error::last_os_error());
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "sem_unlink is not supported on this platform",
        )
    }
}

/// `_multiprocessing.closesocket(handle)`: closes a socket handle.
///
/// Windows-only in CPython; on POSIX the equivalent operation is closing the
/// descriptor, which is what `Connection._close`'s other branch does.
fn multiprocessing_closesocket(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "closesocket() missing required argument 'handle'",
        );
    };
    let fd = match descriptor_argument("closesocket", argument) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: the kernel validates the descriptor and reports EBADF.
        if unsafe { libc::close(fd) } != 0 {
            return raise_descriptor_error(std::io::Error::last_os_error());
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "closesocket is not supported on this platform",
        )
    }
}

/// Validates `Pool(processes)`: `None` selects the CPU count, any other value
/// must be a positive integer.
fn pool_processes(value_arg: i64) -> Result<usize, i64> {
    if value_arg == NONE {
        return Ok(crate::pool::default_processes());
    }
    let Some(processes) = value::as_integer(value_arg) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Pool() 'processes' must be an integer, not {}",
                value::type_name(value_arg)
            ),
        ));
    };
    if processes <= 0 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "Number of processes must be at least 1",
        ));
    }
    Ok(usize::try_from(processes).unwrap_or(usize::MAX))
}

/// Parses the optional `value` argument for the package-level semaphore
/// factories, defaulting to 1 like CPython's `Semaphore()`.
fn package_semaphore_value(args: &[i64]) -> Result<i32, i64> {
    let argument = optional(args, 0);
    if argument == NONE {
        return Ok(1);
    }
    let Some(number) = value::to_bigint(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Semaphore() argument 1 must be int, not {}",
                value::type_name(argument)
            ),
        ));
    };
    number
        .to_i64()
        .and_then(|number| i32::try_from(number).ok())
        .ok_or_else(|| {
            exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
        })
}

fn multiprocessing_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "Process" => {
            let target = match callable_argument("Process()", optional(args, 0)) {
                Ok(target) => target,
                Err(err) => return err,
            };
            let argv = match argument_sequence("Process()", optional(args, 1)) {
                Ok(argv) => argv,
                Err(err) => return err,
            };
            let name = match thread_name(
                "Process()",
                optional(args, 2),
                "Process",
                default_process_counter(),
            ) {
                Ok(name) => name,
                Err(err) => return err,
            };
            value::process_new(target, argv, name)
        }
        "Queue" => match maxsize_argument(optional(args, 0)) {
            Ok(maxsize) => match process::new_queue(maxsize) {
                Ok(queue) => queue,
                Err(message) => {
                    exc::raise_with_message(RUNTIME_ERROR, &format!("Queue(): {message}"))
                }
            },
            Err(err) => err,
        },
        "Pool" => {
            let processes = match pool_processes(optional(args, 0)) {
                Ok(processes) => processes,
                Err(err) => return err,
            };
            match crate::pool::new_pool(processes) {
                Ok(pool) => pool,
                Err(message) => {
                    exc::raise_with_message(RUNTIME_ERROR, &format!("Pool(): {message}"))
                }
            }
        }
        "cpu_count" => encode_int(cpu_count()),
        // The package re-exports the reentrant lock factory, so a call builds
        // the same native lock `threading.RLock()` does.
        "RLock" => value::lock_new_reentrant(),
        // Package-level synchronization factories when the Python wrapper
        // classes are not linked into the program. They are backed by the
        // native POSIX `SemLock` so their state is shared across `fork`.
        "Lock" => semlock::anonymous_lock(1, 1, 1),
        "Semaphore" => match package_semaphore_value(args) {
            Ok(number) => semlock::anonymous_lock(1, number, i32::MAX),
            Err(err) => err,
        },
        "BoundedSemaphore" => match package_semaphore_value(args) {
            Ok(number) => semlock::anonymous_lock(1, number, number),
            Err(err) => err,
        },
        "JoinableQueue" => match maxsize_argument(optional(args, 0)) {
            Ok(maxsize) => process::new_joinable_queue(maxsize).unwrap_or_else(|message| {
                exc::raise_with_message(RUNTIME_ERROR, &format!("JoinableQueue(): {message}"))
            }),
            Err(err) => err,
        },
        "SimpleQueue" => process::new_queue(0).unwrap_or_else(|message| {
            exc::raise_with_message(RUNTIME_ERROR, &format!("SimpleQueue(): {message}"))
        }),
        "get_start_method" => value::str_alloc(process::get_start_method()),
        "get_context" => module_value_by_name("multiprocessing"),
        "SemLock.acquire"
        | "SemLock.release"
        | "SemLock.__enter__"
        | "SemLock.__exit__"
        | "SemLock._count"
        | "SemLock._is_mine"
        | "SemLock._get_value"
        | "SemLock._is_zero"
        | "SemLock._after_fork"
        | "SemLock._rebuild" => semlock::semlock_native_entry(function, args),
        "send" => multiprocessing_send(args),
        "recv" => multiprocessing_recv(args),
        "sem_unlink" => multiprocessing_sem_unlink(args),
        "closesocket" => multiprocessing_closesocket(args),
        "set_start_method" => multiprocessing_set_start_method(args, None),
        _ => missing_attribute("multiprocessing", function),
    }
}

/// `set_start_method(method, force=False)`.
///
/// `method=None` with a truthy `force` clears an explicit selection, matching
/// CPython's `DefaultContext.set_start_method`. The single native context
/// otherwise accepts `fork` and `spawn`; `force` cannot change what is
/// available, so it is only consumed by the binder.
fn multiprocessing_set_start_method(args: &[i64], keywords: Option<&[(String, i64)]>) -> i64 {
    if let Some((name, _)) = keywords.and_then(|keywords| keywords.first()) {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("set_start_method() got an unexpected keyword argument '{name}'"),
        );
    }
    let method = args.first().copied().unwrap_or(NONE);
    let force = args.get(1).copied().unwrap_or(NONE);
    if method == NONE {
        if force != NONE && value::truthy(force) {
            process::reset_start_method();
            return NONE;
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            "set_start_method() argument must be str, not NoneType",
        );
    }
    let Some(method) = value::as_str(method) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "set_start_method() argument must be str, not {}",
                value::type_name(method)
            ),
        );
    };
    match process::set_start_method(method) {
        Ok(()) => NONE,
        Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
    }
}

/// Keyword-aware `multiprocessing` dispatch.
///
/// The shared binder moves the three start-method selectors' declared
/// parameters (`allow_none`, `method`, `force`) into positional slots; any
/// keyword left here is unexpected. Every other call is a positional call
/// whose declared parameters were already bound.
fn multiprocessing_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "get_start_method" => {
            if let Some((name, _)) = keywords.first() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("get_start_method() got an unexpected keyword argument '{name}'"),
                );
            }
            // `allow_none=True` only asks CPython to skip resolving a default
            // context; Hydro always has one resolved start method.
            value::str_alloc(process::get_start_method())
        }
        "get_context" => {
            if let Some((name, _)) = keywords.first() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("get_context() got an unexpected keyword argument '{name}'"),
                );
            }
            module_value_by_name("multiprocessing")
        }
        "set_start_method" => multiprocessing_set_start_method(args, Some(keywords)),
        _ => {
            if let Some(method) = function.strip_prefix("SemLock.") {
                if let Some(&first) = args.first() {
                    if value::as_semlock(first).is_some() {
                        return semlock::semlock_method_kw(first, method, &args[1..], keywords);
                    }
                }
            }
            if let Some((name, _)) = keywords.first() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{function}() got an unexpected keyword argument '{name}'"),
                );
            }
            multiprocessing_call(function, args)
        }
    }
}

/// `multiprocessing.context`: the sibling module the package initializer and
/// every implementation module import.
///
/// The real implementation is the vendored `multiprocessing/context.py`, which
/// the loader compiles as a submodule unit like any other package child; when
/// that unit is already published, its module value is returned unchanged.
/// The fallback only covers a read that happens before the submodule exists
/// (`import multiprocessing; multiprocessing.context`), so the attribute is a
/// module value instead of `AttributeError`, matching CPython's eager
/// `from . import context` binding.
fn multiprocessing_getattr(module: &str, name: &str) -> Option<i64> {
    if module != "multiprocessing" {
        return None;
    }
    if MULTIPROCESSING_EXCEPTIONS.contains(&name) {
        return Some(multiprocessing_exception(name));
    }
    if name != "context" {
        let function = match name {
            "Lock" => value::native_function_new("multiprocessing", "Lock", 0),
            "Semaphore" => value::native_function_new("multiprocessing", "Semaphore", 1),
            "BoundedSemaphore" => {
                value::native_function_new("multiprocessing", "BoundedSemaphore", 1)
            }
            "JoinableQueue" => value::native_function_new("multiprocessing", "JoinableQueue", 1),
            "SimpleQueue" => value::native_function_new("multiprocessing", "SimpleQueue", 0),
            _ => return None,
        };
        return Some(function);
    }
    Some(
        registry_lookup("multiprocessing.context")
            .unwrap_or_else(|| module_value_by_name("multiprocessing.context")),
    )
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(multiprocessing_call),
    call_kw: Some(multiprocessing_call_kw),
    constant_module: Some(multiprocessing_constant),
    getattr_module: Some(multiprocessing_getattr),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
