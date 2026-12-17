//! POSIX semaphore/lock (`_multiprocessing.SemLock`) runtime support.
//!
//! The Python-level `multiprocessing.synchronize` module wraps this native
//! object. State holds a POSIX `sem_t` handle, the lock kind (`RECURSIVE_MUTEX`
//! or `SEMAPHORE`), the bound `maxvalue`, and atomics mirroring CPython's
//! `SemLockObject` bookkeeping (`count`, `last_tid`). Blocking waits enter the
//! collector's parked state so a waiting thread stays scannable.

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use hydro_ir::MethodKind;
use num_bigint::BigInt;
use num_traits::ToPrimitive;

use super::*;

/// Process-wide registry mapping a raw `sem_t *` to the live `SemHandle`.
///
/// `_rebuild(handle, ..., name=None)` shares the owning object's handle so
/// `count` and `last_tid` updates stay shared, exactly as the C object shares
/// one semaphore pointer across rebuilds. Entries hold `Weak` references and
/// are removed when the final strong reference drops.
static SEM_HANDLES: LazyLock<Mutex<HashMap<usize, Weak<SemHandle>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn sem_handles() -> MutexGuard<'static, HashMap<usize, Weak<SemHandle>>> {
    SEM_HANDLES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Owns one POSIX `sem_t` handle and closes it on release.
struct SemHandle {
    ptr: usize,
}

impl Drop for SemHandle {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: `ptr` came from a successful `sem_open`/`sem_close`-owned
            // handle and this is the last strong reference, so no other user
            // can observe it after the close.
            unsafe {
                libc::sem_close(self.ptr as *mut libc::sem_t);
            }
        }
        let mut handles = sem_handles();
        if let Some(weak) = handles.get(&self.ptr) {
            // Remove only when no live Arc remains; a newer handle reusing the
            // same raw address would still have a strong owner.
            if weak.strong_count() == 0 {
                handles.remove(&self.ptr);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self.ptr;
        }
    }
}

fn register_handle(ptr: usize, handle: &Arc<SemHandle>) {
    let mut handles = sem_handles();
    handles.insert(ptr, Arc::downgrade(handle));
}

/// CPython's `SemLock` object state.
pub(crate) struct SemLockState {
    handle: Option<Arc<SemHandle>>,
    handle_raw: usize,
    kind: i32,
    maxvalue: i32,
    name: Option<String>,
    count: AtomicI32,
    last_tid: AtomicI64,
}

/// Whether a `sem_open` return pointer is `SEM_FAILED`.
///
/// POSIX permits both NULL and `(sem_t *)-1`; Linux implementations use one
/// of those two spellings.
#[cfg(unix)]
fn sem_failed(ptr: *mut libc::sem_t) -> bool {
    ptr.is_null() || (ptr as isize) == -1
}

/// Formats an OS error the way CPython's `PyErr_SetFromErrno` does and raises
/// the matching `OSError` subclass (for example `EEXIST` →
/// `FileExistsError`, `ENOENT` → `FileNotFoundError`).
pub(crate) fn raise_os_error(error: std::io::Error) -> i64 {
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    match error.raw_os_error() {
        Some(code) => exc::raise_os_error_with_members(
            &format!("[Errno {code}] {detail}"),
            i64::from(code),
            detail,
            None,
        ),
        None => exc::raise_with_message(OS_ERROR, detail),
    }
}

fn raise_ebadf() -> i64 {
    #[cfg(unix)]
    {
        raise_os_error(std::io::Error::from_raw_os_error(libc::EBADF))
    }
    #[cfg(not(unix))]
    {
        exc::raise_os_error_with_members(
            "[Errno 9] Bad file descriptor",
            9,
            "Bad file descriptor",
            None,
        )
    }
}

fn embedded_null_error() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "embedded null character")
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

impl SemLockState {
    /// Constructs a new POSIX semaphore/lock object.
    pub(crate) fn create(
        kind: i32,
        value: i32,
        maxvalue: i32,
        name: &str,
        unlink: bool,
    ) -> Result<SemLockState, i64> {
        if kind != 0 && kind != 1 {
            return Err(exc::raise_with_message(VALUE_ERROR, "unrecognized kind"));
        }
        let Ok(path) = CString::new(name) else {
            return Err(embedded_null_error());
        };
        #[cfg(unix)]
        {
            let ptr = unsafe {
                libc::sem_open(
                    path.as_ptr(),
                    libc::O_CREAT | libc::O_EXCL,
                    0o600 as libc::c_uint,
                    value as libc::c_uint,
                )
            };
            if sem_failed(ptr) {
                return Err(raise_os_error(std::io::Error::last_os_error()));
            }
            if unlink && unsafe { libc::sem_unlink(path.as_ptr()) } != 0 {
                let error = std::io::Error::last_os_error();
                // SAFETY: the just-opened handle is closed once on the
                // failure path; the error is still pending for the caller.
                unsafe {
                    libc::sem_close(ptr);
                }
                return Err(raise_os_error(error));
            }
            let raw = ptr as usize;
            let handle = Arc::new(SemHandle { ptr: raw });
            register_handle(raw, &handle);
            Ok(SemLockState {
                handle: Some(handle),
                handle_raw: raw,
                kind,
                maxvalue,
                name: if unlink { None } else { Some(name.to_string()) },
                count: AtomicI32::new(0),
                last_tid: AtomicI64::new(0),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (path, value, maxvalue, unlink);
            Err(exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "multiprocessing semaphores are not supported on this platform",
            ))
        }
    }

    /// Rebuilds a `SemLock` from its pickled state (`_rebuild`).
    pub(crate) fn rebuild(
        handle_raw: i64,
        kind: i32,
        maxvalue: i32,
        name: Option<&str>,
    ) -> Result<SemLockState, i64> {
        match name {
            Some(name) => {
                let Ok(path) = CString::new(name) else {
                    return Err(embedded_null_error());
                };
                #[cfg(unix)]
                {
                    // SAFETY: `path` is a valid NUL-terminated C name and the
                    // returned handle is owned by the new `SemHandle`.
                    let ptr = unsafe { libc::sem_open(path.as_ptr(), 0) };
                    if sem_failed(ptr) {
                        return Err(raise_os_error(std::io::Error::last_os_error()));
                    }
                    let raw = ptr as usize;
                    let handle = Arc::new(SemHandle { ptr: raw });
                    register_handle(raw, &handle);
                    Ok(SemLockState {
                        handle: Some(handle),
                        handle_raw: raw,
                        kind,
                        maxvalue,
                        name: Some(name.to_string()),
                        count: AtomicI32::new(0),
                        last_tid: AtomicI64::new(0),
                    })
                }
                #[cfg(not(unix))]
                {
                    let _ = (path, handle_raw);
                    Err(exc::raise_with_message(
                        NOT_IMPLEMENTED_ERROR,
                        "multiprocessing semaphores are not supported on this platform",
                    ))
                }
            }
            None => {
                let raw = handle_raw as usize;
                let shared = sem_handles()
                    .get(&raw)
                    .and_then(|weak| weak.upgrade());
                Ok(SemLockState {
                    handle: shared,
                    handle_raw: raw,
                    kind,
                    maxvalue,
                    name: None,
                    count: AtomicI32::new(0),
                    last_tid: AtomicI64::new(0),
                })
            }
        }
    }

    fn record_acquire(&self, thread: i64) -> i64 {
        self.last_tid.store(thread, Ordering::Release);
        self.count.fetch_add(1, Ordering::AcqRel);
        TRUE
    }

    /// `acquire(blocking, timeout)`: returns `True`/`False` or raises.
    pub(crate) fn acquire(&self, blocking: bool, timeout: Option<f64>) -> i64 {
        let Some(handle) = &self.handle else {
            return raise_ebadf();
        };
        let me = crate::heap::current_thread_id();
        if self.kind == 0
            && self.count.load(Ordering::Acquire) > 0
            && self.last_tid.load(Ordering::Acquire) == me
        {
            self.count.fetch_add(1, Ordering::AcqRel);
            return TRUE;
        }
        #[cfg(unix)]
        {
            let sem = handle.ptr as *mut libc::sem_t;
            let initial = loop {
                // SAFETY: `sem` is a live handle owned by `self`.
                let result = unsafe { libc::sem_trywait(sem) };
                if result == 0 {
                    return self.record_acquire(me);
                }
                let code = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EINVAL);
                if code == libc::EINTR {
                    continue;
                }
                break code;
            };
            if initial != libc::EAGAIN {
                return raise_os_error(std::io::Error::from_raw_os_error(initial));
            }
            if !blocking {
                return FALSE;
            }
            let deadline = timeout.map(deadline_timespec);
            // Park for the stop-the-world collector while blocked; no Hydro
            // allocation may happen between enter and leave.
            heap::blocking_enter();
            let outcome = loop {
                // SAFETY: `sem` is live and `deadline` (when present) lives on
                // this stack for the duration of the call.
                let result = match deadline.as_ref() {
                    Some(stamp) => unsafe { libc::sem_timedwait(sem, stamp) },
                    None => unsafe { libc::sem_wait(sem) },
                };
                if result == 0 {
                    break Ok(());
                }
                let code = std::io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EINVAL);
                if code == libc::EINTR {
                    // `sem_timedwait` retries with the original absolute
                    // deadline, mirroring CPython's loop.
                    continue;
                }
                break Err(code);
            };
            heap::blocking_leave();
            match outcome {
                Ok(()) => self.record_acquire(me),
                Err(code) if code == libc::EAGAIN || code == libc::ETIMEDOUT => FALSE,
                Err(code) => raise_os_error(std::io::Error::from_raw_os_error(code)),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (handle, blocking, timeout, me);
            exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "multiprocessing semaphores are not supported on this platform",
            )
        }
    }

    /// `release()`: returns `None` or raises.
    pub(crate) fn release(&self) -> i64 {
        let Some(handle) = &self.handle else {
            return raise_ebadf();
        };
        #[cfg(unix)]
        {
            let sem = handle.ptr as *mut libc::sem_t;
            if self.kind == 0 {
                if !self.is_mine() {
                    return exc::raise_with_message(
                        crate::exc::ASSERTION_ERROR,
                        "attempt to release recursive lock not owned by thread",
                    );
                }
                let count = self.count.load(Ordering::Acquire);
                if count > 1 {
                    self.count.fetch_sub(1, Ordering::AcqRel);
                    return NONE;
                }
                // Zero the recursion count before waking a waiter: a waiter
                // that immediately acquires must not race an owner restoring
                // the old depth.
                self.count.store(0, Ordering::Release);
                if unsafe { libc::sem_post(sem) } != 0 {
                    let error = std::io::Error::last_os_error();
                    self.count.store(1, Ordering::Release);
                    return raise_os_error(error);
                }
                return NONE;
            }
            let mut sval: libc::c_int = 0;
            loop {
                // SAFETY: `sem` is live and `sval` is a valid out pointer.
                let result = unsafe { libc::sem_getvalue(sem, &mut sval) };
                if result == 0 {
                    break;
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return raise_os_error(error);
            }
            if sval >= self.maxvalue {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "semaphore or lock released too many times",
                );
            }
            // SAFETY: `sem` is a live handle owned by `self`.
            if unsafe { libc::sem_post(sem) } != 0 {
                return raise_os_error(std::io::Error::last_os_error());
            }
            self.count.fetch_sub(1, Ordering::AcqRel);
            NONE
        }
        #[cfg(not(unix))]
        {
            let _ = handle;
            exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "multiprocessing semaphores are not supported on this platform",
            )
        }
    }

    /// Raw recursion/acquire count.
    pub(crate) fn count(&self) -> i64 {
        i64::from(self.count.load(Ordering::Acquire))
    }

    /// Whether the calling thread owns a recursive lock.
    pub(crate) fn is_mine(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
            && self.last_tid.load(Ordering::Acquire) == crate::heap::current_thread_id()
    }

    /// `sem_getvalue`, clamping a negative result to zero.
    pub(crate) fn get_value(&self) -> i64 {
        let Some(handle) = &self.handle else {
            return raise_ebadf();
        };
        #[cfg(unix)]
        {
            let sem = handle.ptr as *mut libc::sem_t;
            let mut sval: libc::c_int = 0;
            loop {
                // SAFETY: `sem` is live and `sval` is a valid out pointer.
                let result = unsafe { libc::sem_getvalue(sem, &mut sval) };
                if result == 0 {
                    break;
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return raise_os_error(error);
            }
            encode_int(i64::from(sval.max(0)))
        }
        #[cfg(not(unix))]
        {
            let _ = handle;
            exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "multiprocessing semaphores are not supported on this platform",
            )
        }
    }

    /// Whether the semaphore value is exactly zero (mirrors CPython without
    /// clamping negative `sem_getvalue` results).
    pub(crate) fn is_zero(&self) -> i64 {
        let Some(handle) = &self.handle else {
            return raise_ebadf();
        };
        #[cfg(unix)]
        {
            let sem = handle.ptr as *mut libc::sem_t;
            let mut sval: libc::c_int = 0;
            loop {
                // SAFETY: `sem` is live and `sval` is a valid out pointer.
                let result = unsafe { libc::sem_getvalue(sem, &mut sval) };
                if result == 0 {
                    break;
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return raise_os_error(error);
            }
            value::bool_value(sval == 0)
        }
        #[cfg(not(unix))]
        {
            let _ = handle;
            exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "multiprocessing semaphores are not supported on this platform",
            )
        }
    }

    /// Resets owner bookkeeping after `fork`.
    pub(crate) fn after_fork(&self) {
        self.count.store(0, Ordering::Release);
        self.last_tid.store(0, Ordering::Release);
    }

    pub(crate) fn handle(&self) -> i64 {
        encode_int(self.handle_raw as i64)
    }

    pub(crate) fn kind_value(&self) -> i64 {
        encode_int(i64::from(self.kind))
    }

    pub(crate) fn maxvalue_value(&self) -> i64 {
        encode_int(i64::from(self.maxvalue))
    }

    pub(crate) fn name_value(&self) -> i64 {
        match &self.name {
            Some(name) => value::str_alloc(name.clone()),
            None => NONE,
        }
    }
}

/// Builds the absolute `CLOCK_REALTIME` deadline for `sem_timedwait`.
#[cfg(unix)]
fn deadline_timespec(timeout: f64) -> libc::timespec {
    let seconds = if timeout.is_nan() || timeout < 0.0 {
        0.0
    } else if timeout.is_infinite() {
        if timeout.is_sign_positive() {
            i64::MAX as f64
        } else {
            0.0
        }
    } else {
        timeout
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(std::time::Duration::ZERO);
    let whole = seconds.trunc();
    let frac = seconds - whole;
    let base_nanos = i128::from(now.subsec_nanos());
    let extra_nanos = (frac * 1_000_000_000.0) as i128;
    let mut total_nanos = base_nanos.saturating_add(extra_nanos);
    let carry = total_nanos / 1_000_000_000;
    total_nanos %= 1_000_000_000;
    let total_secs = i128::from(now.as_secs())
        .saturating_add(whole as i128)
        .saturating_add(carry);
    let max_secs = libc::time_t::MAX as i128;
    let min_secs = libc::time_t::MIN as i128;
    let tv_sec = total_secs.clamp(min_secs, max_secs) as libc::time_t;
    libc::timespec {
        tv_sec,
        tv_nsec: total_nanos as libc::c_long,
    }
}

/// Creates an anonymous semaphore/lock for the package-level `Lock`,
/// `Semaphore`, `BoundedSemaphore` and `RLock` factories when the Python
/// wrapper classes are not linked.
pub(crate) fn anonymous_lock(kind: i32, value: i32, maxvalue: i32) -> i64 {
    static NEXT: AtomicI64 = AtomicI64::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("/hydro_mp_{}_{}", std::process::id(), serial);
    match SemLockState::create(kind, value, maxvalue, &name, true) {
        Ok(state) => value::semlock_new(state),
        Err(err) => err,
    }
}

/// Cached `_multiprocessing.SemLock` class value.
pub(crate) fn semlock_class() -> i64 {
    const KEY: &str = "multiprocessing.SemLock.class";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    const METHODS: [(&str, &str, usize, MethodKind); 10] = [
        ("acquire", "SemLock.acquire", 3, MethodKind::Normal),
        ("release", "SemLock.release", 1, MethodKind::Normal),
        ("__enter__", "SemLock.__enter__", 1, MethodKind::Normal),
        ("__exit__", "SemLock.__exit__", 4, MethodKind::Normal),
        ("_count", "SemLock._count", 1, MethodKind::Normal),
        ("_is_mine", "SemLock._is_mine", 1, MethodKind::Normal),
        ("_get_value", "SemLock._get_value", 1, MethodKind::Normal),
        ("_is_zero", "SemLock._is_zero", 1, MethodKind::Normal),
        ("_after_fork", "SemLock._after_fork", 1, MethodKind::Normal),
        ("_rebuild", "SemLock._rebuild", 5, MethodKind::Classmethod),
    ];
    let mut methods = Vec::with_capacity(METHODS.len());
    let mut roots = Vec::with_capacity(METHODS.len() + 2);
    for (public_name, native_name, arity, kind) in METHODS {
        let function = value::native_function_new("_multiprocessing", native_name, arity);
        roots.push(function);
        methods.push((public_name.to_string(), function, kind));
    }
    let module_name = value::str_alloc("_multiprocessing".to_string());
    roots.push(module_name);
    let limit = encode_int(i64::from(i32::MAX));
    let root_start = heap::root_values(&roots);
    let class = value::class_new_full(
        "SemLock".to_string(),
        NONE,
        methods,
        vec![
            ("SEM_VALUE_MAX".to_string(), limit),
            ("__module__".to_string(), module_name),
        ],
    );
    let class_root = heap::root_values(std::slice::from_ref(&class));
    if class != NONE {
        globals::registry_set(KEY, class);
    }
    heap::release_roots(class_root);
    heap::release_roots(root_start);
    class
}

/// Converts a constructor integer argument through CPython's `PyArg_Parse`
/// `int` rules.
fn constructor_int(v: i64) -> Result<i32, i64> {
    let Some(number) = value::to_bigint(v) else {
        return Err(type_error(&format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(v)
        )));
    };
    let Some(number) = number.to_i64() else {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        ));
    };
    i32::try_from(number).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// Converts a `_rebuild` kind/maxvalue argument with CPython's `long` then
/// `int` range diagnostics.
fn rebuild_int(v: i64) -> Result<i32, i64> {
    let Some(number) = value::to_bigint(v) else {
        return Err(type_error(&format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(v)
        )));
    };
    let Some(number) = number.to_i64() else {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C long",
        ));
    };
    i32::try_from(number).map_err(|_| {
        let message = if number > i64::from(i32::MAX) {
            "signed integer is greater than maximum"
        } else {
            "signed integer is less than minimum"
        };
        exc::raise_with_message(OVERFLOW_ERROR, message)
    })
}

/// Converts a `_rebuild` handle argument (CPython accepts any integer and
/// truncates its pointer-bearing value).
fn rebuild_handle(v: i64) -> Result<i64, i64> {
    let Some(number) = value::to_bigint(v) else {
        return Err(type_error(&format!(
            "_rebuild() argument 1 must be int, not {}",
            value::type_name(v)
        )));
    };
    if let Some(value) = number.to_i64() {
        return Ok(value);
    }
    // Match the C cast/modulo to the platform pointer width.
    let modulus = BigInt::from(u64::MAX) + BigInt::from(1u8);
    let remainder = ((number % &modulus) + &modulus) % &modulus;
    let low = remainder.to_u64().unwrap_or(0);
    Ok(i64::from_ne_bytes(low.to_ne_bytes()))
}

/// Binds the positional-or-keyword constructor arguments `kind, value,
/// maxvalue, name, unlink`.
pub(crate) fn semlock_construct(
    _class: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    const PARAMS: [&str; 5] = ["kind", "value", "maxvalue", "name", "unlink"];
    let total = args.len().saturating_add(keywords.len());
    if total > PARAMS.len() {
        return type_error(&format!(
            "SemLock() takes at most 5 arguments ({total} given)"
        ));
    }
    let mut slots: [Option<i64>; 5] = [None; 5];
    for (index, &item) in args.iter().enumerate() {
        if index >= slots.len() {
            break;
        }
        slots[index] = Some(item);
    }
    let mut unknown: Option<&str> = None;
    for (name, item) in keywords {
        let item = *item;
        let Some(index) = PARAMS.iter().position(|param| *param == name.as_str()) else {
            if unknown.is_none() {
                unknown = Some(name.as_str());
            }
            continue;
        };
        if slots[index].is_some() {
            return type_error(&format!(
                "argument for SemLock() given by name ('{name}') and position ({})",
                index + 1
            ));
        }
        slots[index] = Some(item);
    }
    for (index, name) in PARAMS.iter().enumerate() {
        if slots[index].is_none() {
            return type_error(&format!(
                "SemLock() missing required argument '{name}' (pos {})",
                index + 1
            ));
        }
    }
    if let Some(name) = unknown {
        return type_error(&format!(
            "SemLock() got an unexpected keyword argument '{name}'"
        ));
    }
    let kind_arg = slots[0].unwrap_or(NONE);
    let value_arg = slots[1].unwrap_or(NONE);
    let maxvalue_arg = slots[2].unwrap_or(NONE);
    let name_arg = slots[3].unwrap_or(NONE);
    let unlink_arg = slots[4].unwrap_or(NONE);
    // Parse every integer argument before kind validation, matching CPython's
    // argument parser order.
    let kind = match constructor_int(kind_arg) {
        Ok(kind) => kind,
        Err(err) => return err,
    };
    let value = match constructor_int(value_arg) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let maxvalue = match constructor_int(maxvalue_arg) {
        Ok(maxvalue) => maxvalue,
        Err(err) => return err,
    };
    let Some(name) = value::as_str(name_arg) else {
        return type_error(&format!(
            "SemLock() argument 'name' must be str, not {}",
            value::type_name(name_arg)
        ));
    };
    let unlink = value::truthy(unlink_arg);
    match SemLockState::create(kind, value, maxvalue, name, unlink) {
        Ok(state) => value::semlock_new(state),
        Err(err) => err,
    }
}

/// Parses a timeout argument for `acquire`: `None` means no deadline; numbers
/// (including big integers) convert to `f64`.
fn timeout_argument(v: i64) -> Result<f64, i64> {
    match value::num_of(v) {
        Some(value::Num::Int(n)) => Ok(n as f64),
        Some(value::Num::Float(f)) => Ok(f),
        None => {
            if let Some(number) = value::as_bigint(v) {
                return match value::bigint_to_f64(number) {
                    Some(f) => Ok(f),
                    None => Err(exc::raise_with_message(
                        OVERFLOW_ERROR,
                        "int too large to convert to float",
                    )),
                };
            }
            Err(type_error(&format!(
                "must be real number, not {}",
                value::type_name(v)
            )))
        }
    }
}

/// Parses `_rebuild`'s four arguments and allocates the rebuilt object.
fn rebuild_from_args(args: &[i64]) -> i64 {
    if args.len() != 4 {
        return type_error(&format!(
            "_rebuild() takes exactly 4 arguments ({} given)",
            args.len()
        ));
    }
    let handle = match rebuild_handle(args[0]) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let kind = match rebuild_int(args[1]) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let maxvalue = match rebuild_int(args[2]) {
        Ok(value) => value,
        Err(err) => return err,
    };
    let name_arg = args[3];
    let name = if name_arg == NONE {
        None
    } else {
        match value::as_str(name_arg) {
            Some(name) => Some(name),
            None => {
                return type_error(&format!(
                    "_rebuild() argument 4 must be str or None, not {}",
                    value::type_name(name_arg)
                ))
            }
        }
    };
    match SemLockState::rebuild(handle, kind, maxvalue, name) {
        Ok(state) => value::semlock_new(state),
        Err(err) => err,
    }
}

/// Dispatches a bound `SemLock` method (arguments exclude the receiver).
pub(crate) fn semlock_method(obj: i64, method: &str, args: &[i64]) -> i64 {
    let Some(state) = value::as_semlock(obj) else {
        return type_error(&format!(
            "descriptor '{method}' for '_multiprocessing.SemLock' objects doesn't apply to a '{}' object",
            value::type_name(obj)
        ));
    };
    match method {
        "acquire" => {
            if args.len() > 2 {
                return type_error(&format!(
                    "acquire() takes at most 2 arguments ({} given)",
                    args.len()
                ));
            }
            let blocking = match args.first().copied() {
                None => true,
                Some(flag) => value::truthy(flag),
            };
            let timeout = match args.get(1).copied() {
                None | Some(NONE) => None,
                Some(arg) => match timeout_argument(arg) {
                    Ok(seconds) => Some(seconds),
                    Err(err) => return err,
                },
            };
            state.acquire(blocking, timeout)
        }
        "release" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "SemLock.release() takes no arguments ({} given)",
                    args.len()
                ));
            }
            state.release()
        }
        "__enter__" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "SemLock.__enter__() takes no arguments ({} given)",
                    args.len()
                ));
            }
            state.acquire(true, None)
        }
        "__exit__" => {
            if args.len() > 3 {
                return type_error(&format!(
                    "__exit__ expected at most 3 arguments, got {}",
                    args.len()
                ));
            }
            state.release()
        }
        "_count" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "SemLock._count() takes no arguments ({} given)",
                    args.len()
                ));
            }
            encode_int(state.count())
        }
        "_is_mine" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "SemLock._is_mine() takes no arguments ({} given)",
                    args.len()
                ));
            }
            value::bool_value(state.is_mine())
        }
        "_get_value" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "SemLock._get_value() takes no arguments ({} given)",
                    args.len()
                ));
            }
            state.get_value()
        }
        "_is_zero" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "SemLock._is_zero() takes no arguments ({} given)",
                    args.len()
                ));
            }
            state.is_zero()
        }
        "_after_fork" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "SemLock._after_fork() takes no arguments ({} given)",
                    args.len()
                ));
            }
            state.after_fork();
            NONE
        }
        "locked" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "locked() takes no arguments ({} given)",
                    args.len()
                ));
            }
            state.is_zero()
        }
        "get_value" => {
            if !args.is_empty() {
                return type_error(&format!(
                    "get_value() takes no arguments ({} given)",
                    args.len()
                ));
            }
            state.get_value()
        }
        "_rebuild" => rebuild_from_args(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'_multiprocessing.SemLock' object has no attribute '{method}'"),
        ),
    }
}

/// Keyword-aware bound method dispatch for `SemLock`.
pub(crate) fn semlock_method_kw(
    obj: i64,
    method: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if method != "acquire" {
        if !keywords.is_empty() {
            return type_error(&format!(
                "SemLock.{method}() takes no keyword arguments"
            ));
        }
        return semlock_method(obj, method, args);
    }
    if args.len() > 2 {
        return type_error(&format!(
            "acquire() takes at most 2 arguments ({} given)",
            args.len()
        ));
    }
    let mut slots: [Option<i64>; 2] = [None, None];
    for (index, &item) in args.iter().enumerate() {
        slots[index] = Some(item);
    }
    for (name, item) in keywords {
        let item = *item;
        let index = match name.as_str() {
            "block" => 0,
            "timeout" => 1,
            _ => {
                return type_error(&format!(
                    "acquire() got an unexpected keyword argument '{name}'"
                ))
            }
        };
        if index < args.len() {
            return type_error(&format!(
                "argument for acquire() given by name ('{name}') and position ({})",
                index + 1
            ));
        }
        if slots[index].is_some() {
            return type_error(&format!(
                "acquire() got multiple values for keyword argument '{name}'"
            ));
        }
        slots[index] = Some(item);
    }
    let block = slots[0].unwrap_or(TRUE);
    let timeout = slots[1].unwrap_or(NONE);
    semlock_method(obj, "acquire", &[block, timeout])
}

/// Attribute surface of a `SemLock` instance.
pub(crate) fn semlock_attr(obj: i64, attr: &str) -> i64 {
    let Some(state) = value::as_semlock(obj) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'_multiprocessing.SemLock' object has no attribute '{attr}'"),
        );
    };
    match attr {
        "handle" => state.handle(),
        "kind" => state.kind_value(),
        "maxvalue" => state.maxvalue_value(),
        "name" => state.name_value(),
        "SEM_VALUE_MAX" => encode_int(i64::from(i32::MAX)),
        "__class__" => value::type_class(obj),
        "acquire" | "release" | "__enter__" | "__exit__" | "_count" | "_is_mine"
        | "_get_value" | "_is_zero" | "_after_fork" | "_rebuild" | "locked" | "get_value" => {
            value::bound_method_new(obj, attr.to_string())
        }
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'_multiprocessing.SemLock' object has no attribute '{attr}'"),
        ),
    }
}

/// Read-only attribute enforcement for `SemLock`.
pub(crate) fn semlock_setattr(_obj: i64, attr: &str, _value: i64) -> i64 {
    if matches!(attr, "handle" | "kind" | "maxvalue" | "name") {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "readonly attribute");
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!(
            "'_multiprocessing.SemLock' object has no attribute '{attr}' and no __dict__ for setting new attributes"
        ),
    )
}

/// Native-function dispatch for `SemLock.<method>` calls.
pub(crate) fn semlock_native_entry(function: &str, args: &[i64]) -> i64 {
    let method = function.strip_prefix("SemLock.").unwrap_or(function);
    if method == "_rebuild" {
        if let Some(&first) = args.first() {
            if value::as_semlock(first).is_some() {
                return semlock_method(first, "_rebuild", &args[1..]);
            }
        }
        return match args.len() {
            5 => rebuild_from_args(&args[1..]),
            4 => rebuild_from_args(args),
            count => type_error(&format!(
                "_rebuild() takes exactly 4 arguments ({count} given)"
            )),
        };
    }
    if let Some(&first) = args.first() {
        if value::as_semlock(first).is_some() {
            return semlock_method(first, method, &args[1..]);
        }
        return type_error(&format!(
            "descriptor '{method}' for '_multiprocessing.SemLock' objects doesn't apply to a '{}' object",
            value::type_name(first)
        ));
    }
    type_error(&format!(
        "descriptor '{method}' for '_multiprocessing.SemLock' objects doesn't apply to a '{}' object",
        value::type_name(NONE)
    ))
}
