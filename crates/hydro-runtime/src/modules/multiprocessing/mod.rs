use super::ModuleDef;
use super::*;
use crate::core::globals;
use crate::modules::_thread::{
    argument_sequence, callable_argument, default_process_counter, maxsize_argument, optional,
    thread_name,
};
#[cfg(unix)]
use std::time::{Duration, Instant};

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
        Some(code) => exc::raise_os_error_with_members(
            &format!("[Errno {code}] {detail}"),
            i64::from(code),
            detail,
            None,
        ),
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

/// Borrowed or owned bytes passed to the native framing helpers.
#[cfg(unix)]
enum FramePayload {
    Borrowed(&'static [u8]),
    Owned(Vec<u8>),
}

#[cfg(unix)]
impl FramePayload {
    fn as_slice(&self) -> &[u8] {
        match self {
            FramePayload::Borrowed(bytes) => bytes,
            FramePayload::Owned(bytes) => bytes.as_slice(),
        }
    }
}

/// Extracts a bytes-like argument for `_hydro_send_frame`.
///
/// Immutable storage (`bytes` and contiguous views over it) is borrowed so the
/// write path never copies a payload; mutable/exported buffers (`bytearray`,
/// a `BytesIO`/array view) are copied before parking, since a signal handler
/// may mutate them while the descriptor write waits.
#[cfg(unix)]
fn frame_payload(argument: i64) -> Result<FramePayload, i64> {
    if let Some(bytes) = value::as_bytes(argument) {
        if value::as_bytearray(argument).is_some() {
            return Ok(FramePayload::Owned(bytes.to_vec()));
        }
        return Ok(FramePayload::Borrowed(bytes));
    }
    if let Some(view) = value::as_memoryview(argument) {
        if view.released {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                value::MEMORYVIEW_RELEASED,
            ));
        }
        // A contiguous view maps to one byte range of its exporter; copy that
        // range directly (and borrow immutable `bytes`) instead of walking it
        // element by element.
        let contiguous = view.ndim <= 1
            && view.stride == view.itemsize.max(1) as isize;
        if contiguous {
            let nbytes = view.len().saturating_mul(view.itemsize.max(1));
            if let Some(end) = view.offset.checked_add(nbytes) {
                if value::as_bytearray(view.buffer).is_none() {
                    if let Some(base) = value::as_bytes(view.buffer) {
                        if end <= base.len() {
                            return Ok(FramePayload::Borrowed(&base[view.offset..end]));
                        }
                    }
                }
                if let Some(base) = value::as_bytes(view.buffer) {
                    if end <= base.len() {
                        return Ok(FramePayload::Owned(base[view.offset..end].to_vec()));
                    }
                }
                if crate::modules::io::memio_bytes_instance(view.buffer) {
                    if let Some(snapshot) =
                        crate::modules::io::memio_export_snapshot(view.buffer)
                    {
                        if end <= snapshot.len() {
                            if view.offset == 0 && end == snapshot.len() {
                                return Ok(FramePayload::Owned(snapshot));
                            }
                            return Ok(FramePayload::Owned(
                                snapshot[view.offset..end].to_vec(),
                            ));
                        }
                    }
                }
                if let Some(snapshot) =
                    crate::modules::array_mod::buffer_snapshot(view.buffer)
                {
                    if end <= snapshot.len() {
                        if view.offset == 0 && end == snapshot.len() {
                            return Ok(FramePayload::Owned(snapshot));
                        }
                        return Ok(FramePayload::Owned(
                            snapshot[view.offset..end].to_vec(),
                        ));
                    }
                }
            }
        }
        return match value::memoryview_bytes(view) {
            Ok(bytes) => Ok(FramePayload::Owned(bytes)),
            Err(message) => Err(exc::raise_with_message(VALUE_ERROR, message)),
        };
    }
    if let Some(bytes) = crate::modules::array_mod::buffer_snapshot(argument) {
        return Ok(FramePayload::Owned(bytes));
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "a bytes-like object is required, not '{}'",
            value::type_name(argument)
        ),
    ))
}

/// Reads exactly `len` bytes into uninitialized staging storage, parking the
/// thread for the collector around each blocking `read(2)`.
///
/// EOF before any byte of the current field is `EOFError` (CPython's
/// `Connection._recv` treats each header/payload read that way); EOF after a
/// partial field is the mid-message `OSError`.
#[cfg(unix)]
fn read_frame_exact(fd: libc::c_int, ptr: *mut u8, len: usize) -> Result<(), i64> {
    let mut filled = 0usize;
    while filled < len {
        heap::blocking_enter();
        // SAFETY: `ptr..ptr+len` is writable staging storage supplied by the
        // caller and the kernel validates `fd`.
        let read = unsafe {
            libc::read(
                fd,
                ptr.add(filled).cast::<libc::c_void>(),
                len - filled,
            )
        };
        heap::blocking_leave();
        if read > 0 {
            filled += read as usize;
            continue;
        }
        if read == 0 {
            if filled == 0 {
                return Err(exc::raise_with_message(exc::EOF_ERROR, ""));
            }
            return Err(exc::raise_with_message(
                OS_ERROR,
                "got end of file during message",
            ));
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EINTR) {
            crate::modules::signal_mod::dispatch_pending();
            if exc::pending() {
                return Err(NONE);
            }
            continue;
        }
        return Err(raise_descriptor_error(error));
    }
    Ok(())
}

/// Writes one CPython-framed message, using scatter/gather so a small payload
/// shares the syscall with its header without being concatenated first.
#[cfg(unix)]
fn write_frame_exact(fd: libc::c_int, payload: &[u8]) -> Result<(), i64> {
    let mut header4 = [0u8; 4];
    let mut header8 = [0u8; 8];
    let mut iovs = [
        libc::iovec {
            iov_base: std::ptr::null_mut(),
            iov_len: 0,
        },
        libc::iovec {
            iov_base: std::ptr::null_mut(),
            iov_len: 0,
        },
        libc::iovec {
            iov_base: std::ptr::null_mut(),
            iov_len: 0,
        },
    ];
    let mut count = 0usize;
    if payload.len() <= 0x7fff_ffff {
        header4.copy_from_slice(&(payload.len() as i32).to_be_bytes());
        iovs[count].iov_base = header4.as_mut_ptr() as *mut libc::c_void;
        iovs[count].iov_len = 4;
        count += 1;
    } else {
        header4.copy_from_slice(&(-1i32).to_be_bytes());
        header8.copy_from_slice(&(payload.len() as u64).to_be_bytes());
        iovs[count].iov_base = header4.as_mut_ptr() as *mut libc::c_void;
        iovs[count].iov_len = 4;
        count += 1;
        iovs[count].iov_base = header8.as_mut_ptr() as *mut libc::c_void;
        iovs[count].iov_len = 8;
        count += 1;
    }
    if !payload.is_empty() {
        iovs[count].iov_base = payload.as_ptr() as *mut libc::c_void;
        iovs[count].iov_len = payload.len();
        count += 1;
    }
    let mut first = 0usize;
    while first < count {
        if iovs[first].iov_len == 0 {
            first += 1;
            continue;
        }
        heap::blocking_enter();
        // SAFETY: every iovec from `first` points at readable bytes in the
        // header arrays or `payload` for the duration of the call, and the
        // kernel validates `fd`.
        let written = unsafe {
            libc::writev(
                fd,
                iovs.as_ptr().add(first),
                (count - first) as libc::c_int,
            )
        };
        heap::blocking_leave();
        if written > 0 {
            let mut consumed = written as usize;
            while consumed > 0 && first < count {
                let remaining = iovs[first].iov_len;
                if consumed >= remaining {
                    consumed -= remaining;
                    iovs[first].iov_len = 0;
                    first += 1;
                } else {
                    // SAFETY: `consumed < remaining`, so advancing inside this
                    // iovec stays within the same backing buffer.
                    iovs[first].iov_base = unsafe {
                        (iovs[first].iov_base as *mut u8).add(consumed) as *mut libc::c_void
                    };
                    iovs[first].iov_len = remaining - consumed;
                    consumed = 0;
                }
            }
            continue;
        }
        if written == 0 {
            return Err(raise_descriptor_error(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            )));
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EINTR) {
            crate::modules::signal_mod::dispatch_pending();
            if exc::pending() {
                return Err(NONE);
            }
            continue;
        }
        return Err(raise_descriptor_error(error));
    }
    Ok(())
}

/// Declared length of a frame: the signed 4-byte header value, or the unsigned
/// 64-bit size following a `-1` marker.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum FrameLength {
    Signed(i64),
    Extended(u64),
}

/// `size > maxsize` with CPython's integer comparison semantics (including
/// big-int and float limits, which `Connection.recv_bytes` accepts through the
/// regular `<` check).
#[cfg(unix)]
fn frame_size_exceeds(length: FrameLength, maxsize: i64) -> Result<bool, i64> {
    if maxsize == NONE {
        return Ok(false);
    }
    let as_bigint = |length: FrameLength| match length {
        FrameLength::Signed(size) => num_bigint::BigInt::from(size),
        FrameLength::Extended(size) => num_bigint::BigInt::from(size),
    };
    if let Some(limit) = value::as_integer(maxsize) {
        return Ok(match length {
            FrameLength::Signed(size) => size > limit,
            FrameLength::Extended(size) => limit < 0 || size > limit as u64,
        });
    }
    if let Some(float) = value::as_float(maxsize) {
        let size = as_bigint(length);
        return Ok(value::bigint_cmp_f64(&size, float) == Some(std::cmp::Ordering::Greater));
    }
    if let Some(limit) = value::as_bigint(maxsize) {
        return Ok(as_bigint(length).cmp(limit) == std::cmp::Ordering::Greater);
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'>' not supported between instances of 'int' and '{}'",
            value::type_name(maxsize)
        ),
    ))
}

/// `_multiprocessing._hydro_send_frame(fd, buf)`: writes one CPython
/// `Connection` frame (4-byte `!i` length, or `-1` + `!Q` for payloads above
/// `0x7fffffff`) using `writev(2)`, retrying partial writes and `EINTR`.
#[cfg(unix)]
fn multiprocessing_send_frame(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_hydro_send_frame() missing required argument 'fd'",
        );
    };
    let fd = match descriptor_argument("_hydro_send_frame", argument) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let Some(&buffer_argument) = args.get(1) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_hydro_send_frame() missing required argument 'buf'",
        );
    };
    let roots = heap::root_values(&[buffer_argument]);
    let outcome = (|| -> i64 {
        let payload = match frame_payload(buffer_argument) {
            Ok(payload) => payload,
            Err(err) => return err,
        };
        match write_frame_exact(fd, payload.as_slice()) {
            Ok(()) => NONE,
            Err(err) => err,
        }
    })();
    heap::release_roots(roots);
    outcome
}

#[cfg(not(unix))]
fn multiprocessing_send_frame(args: &[i64]) -> i64 {
    let _ = args;
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "_hydro_send_frame is not supported on this platform",
    )
}

/// `_multiprocessing._hydro_recv_frame(fd, maxsize=None)`: reads one framed
/// message and returns its payload as `bytes`, or `None` when `maxsize`
/// rejects the declared size (leaving the payload unread, as CPython does).
#[cfg(unix)]
fn multiprocessing_recv_frame(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_hydro_recv_frame() missing required argument 'fd'",
        );
    };
    let fd = match descriptor_argument("_hydro_recv_frame", argument) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let maxsize = args.get(1).copied().unwrap_or(NONE);
    let mut header = [0u8; 4];
    if let Err(err) = read_frame_exact(fd, header.as_mut_ptr(), header.len()) {
        return err;
    }
    let first = i32::from_be_bytes(header);
    let (length, payload_len) = if first == -1 {
        let mut extended = [0u8; 8];
        if let Err(err) = read_frame_exact(fd, extended.as_mut_ptr(), extended.len()) {
            return err;
        }
        let size = u64::from_be_bytes(extended);
        (FrameLength::Extended(size), usize::try_from(size).ok())
    } else if first < 0 {
        // CPython's `_recv(negative)` consumes no payload and returns nothing.
        (FrameLength::Signed(i64::from(first)), Some(0usize))
    } else {
        (FrameLength::Signed(i64::from(first)), Some(first as usize))
    };
    match frame_size_exceeds(length, maxsize) {
        Ok(true) => return NONE,
        Ok(false) => {}
        Err(err) => return err,
    }
    let Some(payload_len) = payload_len else {
        return exc::raise_with_message(exc::MEMORY_ERROR, "_hydro_recv_frame: out of memory");
    };
    let mut payload: Vec<u8> = Vec::new();
    if payload_len > 0 {
        if payload.try_reserve_exact(payload_len).is_err() {
            return exc::raise_with_message(
                exc::MEMORY_ERROR,
                "_hydro_recv_frame: out of memory",
            );
        }
        let ptr = payload.spare_capacity_mut().as_mut_ptr().cast::<u8>();
        if let Err(err) = read_frame_exact(fd, ptr, payload_len) {
            return err;
        }
        // SAFETY: `read_frame_exact` initialised every byte of the reserved
        // capacity before returning `Ok`.
        unsafe {
            payload.set_len(payload_len);
        }
    }
    value::bytes_new(payload)
}

#[cfg(not(unix))]
fn multiprocessing_recv_frame(args: &[i64]) -> i64 {
    let _ = args;
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "_hydro_recv_frame is not supported on this platform",
    )
}

/// `_multiprocessing._hydro_fd_ready(fd)`: zero-timeout readiness probe used
/// by `Connection.poll(0)`; returns `True` when `poll(2)` reports readiness
/// and `False` otherwise.
#[cfg(unix)]
fn multiprocessing_fd_ready(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_hydro_fd_ready() missing required argument 'fd'",
        );
    };
    let fd = match descriptor_argument("_hydro_fd_ready", argument) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let mut entry = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one initialised `pollfd` is passed with count 1 and a zero
        // timeout, so the call cannot block and needs no collector parking.
        let result = unsafe { libc::poll(&mut entry, 1, 0) };
        if result >= 0 {
            return if result > 0 { TRUE } else { FALSE };
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EINTR) {
            crate::modules::signal_mod::dispatch_pending();
            if exc::pending() {
                return NONE;
            }
            continue;
        }
        return raise_descriptor_error(error);
    }
}

#[cfg(not(unix))]
fn multiprocessing_fd_ready(args: &[i64]) -> i64 {
    let _ = args;
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "_hydro_fd_ready is not supported on this platform",
    )
}

/// Outcome of a `multiprocessing.connection.wait` timeout.
#[cfg(unix)]
enum WaitTimeout {
    /// Wait until an object becomes ready (`timeout is None`).
    Infinite,
    /// Poll once without blocking (`timeout <= 0`).
    Zero,
    /// Wait until this monotonic deadline (`timeout > 0`).
    Deadline(Instant),
}

/// Builds the `ValueError` CPython's `selectors._fileobj_to_fd` raises for an
/// object that is neither an integer nor exposes a usable `fileno()`.
#[cfg(unix)]
fn wait_invalid_file_object(item: i64) -> i64 {
    exc::raise_with_message(
        VALUE_ERROR,
        &format!("Invalid file object: {}", value::repr(item)),
    )
}

/// Converts an integer file descriptor, rejecting negatives and values that
/// do not fit the C `int` `poll(2)` takes.
#[cfg(unix)]
fn wait_fd_from_integer(integer: i64) -> Result<i32, i64> {
    if integer < 0 {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            &format!("Invalid file descriptor: {integer}"),
        ));
    }
    i32::try_from(integer).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// Resolves one `connection.wait` object to its file descriptor.
///
/// Mirrors `selectors._fileobj_to_fd`: integers (including `bool` and `int`
/// subclasses) are descriptors directly; every other object's `fileno()` is
/// called and converted with `int(...)`. `AttributeError`/`TypeError`/
/// `ValueError` become the selector's `ValueError`, while any other exception
/// raised by the `fileno()` method (for example `OSError` on a closed
/// connection) propagates unchanged.
#[cfg(unix)]
fn wait_file_descriptor(item: i64) -> Result<i32, i64> {
    if let Some(integer) = value::as_integer(item) {
        return wait_fd_from_integer(integer);
    }
    if let Some(big) = value::as_bigint(item) {
        if value::bigint_cmp_f64(big, 0.0) == Some(std::cmp::Ordering::Less) {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                &format!("Invalid file descriptor: {}", value::repr(item)),
            ));
        }
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        ));
    }
    let method = crate::core::methods::getattr(item, b"fileno".as_ptr(), b"fileno".len());
    if exc::pending() {
        let tag = exc::pending_tag();
        if tag == i64::from(ATTRIBUTE_ERROR)
            || tag == i64::from(TYPE_ERROR)
            || tag == i64::from(VALUE_ERROR)
        {
            exc::clear();
            return Err(wait_invalid_file_object(item));
        }
        return Err(NONE);
    }
    let result = crate::builtins::call(method, 0, std::ptr::null());
    if exc::pending() {
        let tag = exc::pending_tag();
        if tag == i64::from(ATTRIBUTE_ERROR)
            || tag == i64::from(TYPE_ERROR)
            || tag == i64::from(VALUE_ERROR)
        {
            exc::clear();
            return Err(wait_invalid_file_object(item));
        }
        return Err(NONE);
    }
    // `int(obj.fileno())`: common integer results pass straight through; other
    // convertible results (floats, strings, `__int__`/`__index__` objects) take
    // the builtin conversion path.
    let fd_value = if value::as_integer(result).is_some() || value::as_bigint(result).is_some() {
        result
    } else {
        let converted = crate::builtins::to_int(result);
        if exc::pending() {
            let tag = exc::pending_tag();
            if tag == i64::from(ATTRIBUTE_ERROR)
                || tag == i64::from(TYPE_ERROR)
                || tag == i64::from(VALUE_ERROR)
            {
                exc::clear();
                return Err(wait_invalid_file_object(item));
            }
            return Err(NONE);
        }
        converted
    };
    if let Some(integer) = value::as_integer(fd_value) {
        return wait_fd_from_integer(integer);
    }
    if let Some(big) = value::as_bigint(fd_value) {
        if value::bigint_cmp_f64(big, 0.0) == Some(std::cmp::Ordering::Less) {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                &format!("Invalid file descriptor: {}", value::repr(fd_value)),
            ));
        }
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        ));
    }
    Err(wait_invalid_file_object(item))
}

/// Parses the numeric `timeout` seconds argument the way
/// `selectors.PollSelector.select` does: `None` blocks forever, non-positive
/// values poll once, and positive values get a monotonic deadline whose
/// remaining time is rounded up to whole milliseconds.
#[cfg(unix)]
fn wait_timeout(argument: i64) -> Result<WaitTimeout, i64> {
    if argument == NONE {
        return Ok(WaitTimeout::Infinite);
    }
    let seconds = if let Some(integer) = value::as_integer(argument) {
        integer as f64
    } else if let Some(big) = value::as_bigint(argument) {
        if value::bigint_cmp_f64(big, 0.0) == Some(std::cmp::Ordering::Less) {
            return Ok(WaitTimeout::Zero);
        }
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "int too large to convert to float",
        ));
    } else if let Some(float) = value::as_float(argument) {
        float
    } else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "unsupported operand type(s) for +: 'float' and '{}'",
                value::type_name(argument)
            ),
        ));
    };
    if seconds.is_nan() {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "cannot convert float NaN to integer",
        ));
    }
    if seconds <= 0.0 {
        return Ok(WaitTimeout::Zero);
    }
    if seconds.is_infinite() {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "cannot convert float infinity to integer",
        ));
    }
    // `poll(2)` takes a signed millisecond value; cap the deadline to its
    // largest positive timeout so an oversized value behaves like a very long
    // wait instead of overflowing the syscall argument.
    let max_seconds = i32::MAX as f64 / 1000.0;
    let deadline = Instant::now() + Duration::from_secs_f64(seconds.min(max_seconds));
    Ok(WaitTimeout::Deadline(deadline))
}

/// Polls the resolved descriptors, parking the calling thread for the collector
/// while it can block. No Python value is allocated while parked.
#[cfg(unix)]
fn wait_poll(fds: &mut [libc::pollfd], timeout: &WaitTimeout) -> Result<i32, i64> {
    loop {
        let millis = match timeout {
            WaitTimeout::Infinite => -1,
            WaitTimeout::Zero => 0,
            WaitTimeout::Deadline(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let millis = remaining.as_nanos().saturating_add(999_999) / 1_000_000;
                millis.min(i32::MAX as u128) as i32
            }
        };
        let blocking = millis != 0;
        if blocking {
            heap::blocking_enter();
        }
        // SAFETY: `fds` is a valid mutable array of `len` pollfd elements.
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
        if blocking {
            heap::blocking_leave();
        }
        if result >= 0 {
            return Ok(result);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EINTR) {
            // PEP 475: run pending Python signal handlers; a handler that
            // raised leaves its exception pending for the caller. Otherwise
            // retry with the recomputed remaining timeout.
            crate::modules::signal_mod::dispatch_pending();
            if exc::pending() {
                return Err(NONE);
            }
            continue;
        }
        return Err(raise_descriptor_error(error));
    }
}

/// `_multiprocessing._hydro_wait_objects(object_list, timeout=None)`: the
/// native POSIX implementation behind the patched `connection.wait`.
///
/// Resolves each object's descriptor with selector register validation
/// (duplicate descriptors raise `KeyError`), waits with `poll(2)` for
/// `POLLIN`, and returns the ready `object_list` items in input order. The
/// caller's list/tuple items are rooted across resolution and the wait; the
/// ready Python list is built only after the thread has unparked.
#[cfg(unix)]
fn multiprocessing_wait_objects_inner(object_list: i64, timeout_arg: i64) -> i64 {
    let items: Vec<i64> = if let Some(items) = value::as_list(object_list) {
        items.to_vec()
    } else if let Some(items) = value::as_tuple(object_list) {
        items.to_vec()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "expected a list or tuple, not {}",
                value::type_name(object_list)
            ),
        );
    };
    let item_roots = heap::root_values(&items);
    let outcome = (|| -> i64 {
        let mut fds: Vec<libc::pollfd> = Vec::with_capacity(items.len());
        let mut seen = std::collections::HashSet::with_capacity(items.len());
        for &item in &items {
            let fd = match wait_file_descriptor(item) {
                Ok(fd) => fd,
                Err(err) => return err,
            };
            if !seen.insert(fd) {
                let message = format!(
                    "{} (FD {fd}) is already registered",
                    value::repr(item)
                );
                if exc::pending() {
                    return NONE;
                }
                return exc::raise_with_message(exc::KEY_ERROR, &message);
            }
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let timeout = match wait_timeout(timeout_arg) {
            Ok(timeout) => timeout,
            Err(err) => return err,
        };
        let result = match wait_poll(&mut fds, &timeout) {
            Ok(result) => result,
            Err(err) => return err,
        };
        if result == 0 {
            return value::list_new(Vec::new());
        }
        let mut ready = Vec::with_capacity(fds.len());
        for (index, entry) in fds.iter().enumerate() {
            if entry.revents != 0 {
                ready.push(items[index]);
            }
        }
        value::list_new(ready)
    })();
    heap::release_roots(item_roots);
    outcome
}

#[cfg(unix)]
fn multiprocessing_wait_objects(args: &[i64]) -> i64 {
    let Some(&object_list) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_hydro_wait_objects() missing required argument 'object_list'",
        );
    };
    let timeout_arg = args.get(1).copied().unwrap_or(NONE);
    let container_roots = heap::root_values(&[object_list]);
    let outcome = multiprocessing_wait_objects_inner(object_list, timeout_arg);
    heap::release_roots(container_roots);
    outcome
}

#[cfg(not(unix))]
fn multiprocessing_wait_objects(args: &[i64]) -> i64 {
    let _ = args;
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "_hydro_wait_objects is not supported on this platform",
    )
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
        "_hydro_wait_objects" => multiprocessing_wait_objects(args),
        "_hydro_send_frame" => multiprocessing_send_frame(args),
        "_hydro_recv_frame" => multiprocessing_recv_frame(args),
        "_hydro_fd_ready" => multiprocessing_fd_ready(args),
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
    #[cfg(unix)]
    if module == "_multiprocessing" {
        let (function_name, arity) = match name {
            "_hydro_wait_objects" => ("_hydro_wait_objects", 2),
            "_hydro_send_frame" => ("_hydro_send_frame", 2),
            "_hydro_recv_frame" => ("_hydro_recv_frame", 2),
            "_hydro_fd_ready" => ("_hydro_fd_ready", 1),
            _ => ("", 0),
        };
        if arity != 0 {
            return Some(value::native_function_cached(
                "_multiprocessing",
                function_name,
                arity,
            ));
        }
    }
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

/// Supplemental arity entry for the patched `connection.wait` helper.
///
/// `_multiprocessing` has no central spec member of its own for this internal
/// accelerator, so the directory-owned table supplies its signature (the
/// `specs.rs` table keeps the SemLock methods).
static HYDRO_WAIT_OBJECTS_SPEC: stdlib::FunctionSpec =
    native_keyword_member("_hydro_wait_objects", 1, 2, &["object_list", "timeout"]);

/// Supplemental arity entries for the native connection framing helpers.
static HYDRO_SEND_FRAME_SPEC: stdlib::FunctionSpec =
    native_keyword_member("_hydro_send_frame", 2, 2, &["fd", "buf"]);
static HYDRO_RECV_FRAME_SPEC: stdlib::FunctionSpec =
    native_keyword_member("_hydro_recv_frame", 1, 2, &["fd", "maxsize"]);
static HYDRO_FD_READY_SPEC: stdlib::FunctionSpec =
    native_keyword_member("_hydro_fd_ready", 1, 1, &["fd"]);

fn multiprocessing_function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    match name {
        "_hydro_wait_objects" => Some(&HYDRO_WAIT_OBJECTS_SPEC),
        "_hydro_send_frame" => Some(&HYDRO_SEND_FRAME_SPEC),
        "_hydro_recv_frame" => Some(&HYDRO_RECV_FRAME_SPEC),
        "_hydro_fd_ready" => Some(&HYDRO_FD_READY_SPEC),
        _ => specs::function_spec(name),
    }
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(multiprocessing_call),
    call_kw: Some(multiprocessing_call_kw),
    constant_module: Some(multiprocessing_constant),
    getattr_module: Some(multiprocessing_getattr),
    function_spec: Some(multiprocessing_function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
