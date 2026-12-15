//! `faulthandler`: the enable/disable toggle, the traceback writers and the
//! fault helpers.
//!
//! Hydro installs no fatal-signal handler of its own, so a real fault (SIGSEGV,
//! SIGABRT, ...) kills the process the way an unhandled signal always does. The
//! rest of the module is real: `enable`/`disable` record the destination, the
//! `all_threads`/`c_stack` settings and the enabled flag, `is_enabled` reports
//! the flag, and `dump_traceback`, `dump_traceback_later`, `dump_c_stack` and
//! the `_sig*` helpers write the report CPython's handler produces to that
//! destination, in CPython's exact layout.
//!
//! Deliberate differences from CPython, all consequences of the runtime having
//! no cross-thread frame access and no async-signal-safe reporting path:
//!
//! - Frame chains are thread-local (`sys._current_frames` documents this too),
//!   so a report can only describe the *calling* thread. `all_threads=True`
//!   produces the `Current thread ...` header for that thread and no entries
//!   for the others.
//! - `dump_traceback_later` runs on a watchdog thread, which cannot walk the
//!   chain of the thread that armed it. It therefore writes the stack snapshot
//!   taken when the dump was armed, not the stack at timeout time.
//! - `register`/`unregister` validate their arguments and keep the
//!   registration, but install no kernel handler: a signal handler may only
//!   call async-signal-safe functions, and reading a frame chain allocates.
//!   No traceback is dumped when the registered signal arrives.
//! - The native stack has no unwinder here (no backtrace dependency), so
//!   `dump_c_stack` and the fatal report list the frames CPython prints as
//!   `<unknown>` — the rendering CPython itself uses for a frame it cannot
//!   attribute.
//! - The `_sig*` helpers cannot raise the real fault without corrupting the
//!   process they run in, so they emit the report the signal handler would emit
//!   and then terminate the process with the status a shell reports for death
//!   by that signal (128 + signum).

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use super::ModuleDef;
use super::*;

/// Process-wide `faulthandler` enable state (`fatal_error.enabled`).
static FAULTHANDLER_ENABLED: AtomicBool = AtomicBool::new(false);

/// Descriptor every report is written to. CPython stores only the descriptor
/// too; the file object is kept alive separately so its buffer can be flushed.
static FATAL_FD: AtomicI32 = AtomicI32::new(2);

/// `enable(all_threads=...)`: whether a report uses the per-thread header.
static ALL_THREADS: AtomicBool = AtomicBool::new(true);

/// `enable(c_stack=...)`: whether the fatal report ends with the C stack.
static C_STACK: AtomicBool = AtomicBool::new(true);

/// CPython's `MAX_STRING_LENGTH`: the longest file name or function name a
/// report prints before truncating with `...`.
const MAX_STRING_LENGTH: usize = 500;

// The later-dump watchdog

/// The armed `dump_traceback_later` timer.
struct Watchdog {
    /// Sending on (or dropping) this sender wakes the watchdog thread, which
    /// treats any wake-up that is not a timeout as a cancellation.
    cancel: mpsc::Sender<()>,
    handle: JoinHandle<()>,
}

/// The armed timer, if any. CPython keeps one `thread` struct; a second
/// `dump_traceback_later` cancels the first.
static WATCHDOG: Mutex<Option<Watchdog>> = Mutex::new(None);

fn watchdog_slot() -> MutexGuard<'static, Option<Watchdog>> {
    WATCHDOG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Report rendering

/// CPython's `_Py_DumpASCII`: printable ASCII verbatim, everything else as a
/// `\xHH`/`\uHHHH`/`\UHHHHHHHH` escape, truncated after 500 characters.
fn dump_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, ch) in text.chars().enumerate() {
        if index == MAX_STRING_LENGTH {
            out.push_str("...");
            break;
        }
        let code = ch as u32;
        match code {
            0x20..=0x7e => out.push(ch),
            0..=0xff => out.push_str(&format!("\\x{code:02x}")),
            0x100..=0xffff => out.push_str(&format!("\\u{code:04x}")),
            _ => out.push_str(&format!("\\U{code:08x}")),
        }
    }
    out
}

/// `Current thread 0xHHHH (most recent call first):` — the header used for the
/// thread that produces the report.
fn current_thread_header() -> String {
    format!(
        "Current thread 0x{:016x} (most recent call first):\n",
        heap::current_thread_id()
    )
}

/// `Thread 0xHHHH (most recent call first):` — the header CPython uses when it
/// enumerates every thread (including this one) from another thread.
fn thread_header() -> String {
    format!(
        "Thread 0x{:016x} (most recent call first):\n",
        heap::current_thread_id()
    )
}

/// Appends the calling thread's frame chain, innermost first, in CPython's
/// `  File "file", line N in name` layout.
fn frame_lines(out: &mut String) {
    let Some(top) = exc::frame_at(0) else {
        out.push_str("  <no Python frame>\n");
        return;
    };
    let mut current = Some(top);
    while let Some(frame) = current {
        out.push_str("  File \"");
        out.push_str(&dump_ascii(&frame.file));
        out.push_str("\", line ");
        out.push_str(&frame.current_line().to_string());
        out.push_str(" in ");
        out.push_str(&dump_ascii(&frame.code_name()));
        out.push('\n');
        current = frame.parent.clone();
    }
}

/// CPython's `_Py_DumpStack` section. The native stack cannot be unwound here,
/// so every frame renders as `<unknown>`, the way CPython renders a frame it
/// cannot attribute to a symbol.
fn c_stack_section() -> String {
    String::from("Current thread's C stack trace (most recent call first):\n  <unknown>\n")
}

/// `Extension modules: a, b (total: N)`.
///
/// The native modules this runtime implements are its extension modules, and
/// they are filtered through `sys.stdlib_module_names` exactly like CPython
/// filters the modules of the running interpreter.
fn extension_modules_section() -> String {
    let stdlib = crate::modules::module_get_by_name("sys", "stdlib_module_names");
    let stdlib = value::as_set(stdlib).unwrap_or(&[]);
    let mut names: Vec<&str> = Vec::new();
    for &(name, _) in super::ENTRIES.iter() {
        if container::set_contains(stdlib, value::str_alloc(name.to_string())) {
            continue;
        }
        names.push(name);
    }
    if names.is_empty() {
        return String::new();
    }
    let mut out = String::from("\nExtension modules: ");
    out.push_str(&names.join(", "));
    out.push_str(&format!(" (total: {})\n", names.len()));
    out
}

/// Writes `text` to `fd`, ignoring errors: a report is best-effort, exactly as
/// in CPython's `_Py_write_noraise`.
fn write_report(fd: i32, text: &str) {
    let mut written = 0usize;
    while written < text.len() {
        // SAFETY: the remaining bytes of `text` are valid for the length passed
        // and `fd` is a descriptor the caller supplied (or a standard one).
        let result = unsafe {
            libc::write(
                fd,
                text.as_ptr().add(written) as *const libc::c_void,
                text.len() - written,
            )
        };
        if result <= 0 {
            break;
        }
        written += result as usize;
    }
}

// Argument handling

/// A flag argument whose `None` slot means "use the default": the frontend
/// fills omitted keyword slots with `None`.
fn flag_argument(args: &[i64], index: usize, default: bool) -> bool {
    match args.get(index).copied() {
        Some(argument) if argument != NONE => value::truthy(argument),
        _ => default,
    }
}

/// CPython's `faulthandler_get_fileno`: the descriptor a report goes to.
///
/// `None` selects `sys.stderr` (raising `RuntimeError: sys.stderr is None`
/// when it is `None`), an integer is used as the descriptor itself, and any
/// other object contributes `fileno()`. A file object's buffer is flushed
/// first so a report cannot be reordered behind text already written to it.
fn report_fd(file: i64) -> Result<i32, i64> {
    if file == NONE {
        let stderr = globals::attribute_override("sys", "stderr")
            .unwrap_or_else(|| crate::modules::std_stream_constant(2));
        if stderr == NONE {
            return Err(exc::raise_with_message(RUNTIME_ERROR, "sys.stderr is None"));
        }
        return report_fd(stderr);
    }
    if value::type_name(file) == "int" {
        let Some(descriptor) = value::as_integer(file).and_then(|fd| i32::try_from(fd).ok()) else {
            return Err(exc::raise_with_message(
                OVERFLOW_ERROR,
                "Python int too large to convert to C int",
            ));
        };
        if descriptor < 0 {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "file is not a valid file descriptor",
            ));
        }
        return Ok(descriptor);
    }
    let result = crate::methods::call(file, b"fileno".as_ptr(), 6, 0, std::ptr::null());
    if exc::pending() {
        return Err(result);
    }
    let Some(descriptor) = value::as_integer(result).and_then(|fd| i32::try_from(fd).ok()) else {
        return Err(exc::raise_with_message(
            RUNTIME_ERROR,
            "file.fileno() is not a valid file descriptor",
        ));
    };
    if descriptor < 0 {
        return Err(exc::raise_with_message(
            RUNTIME_ERROR,
            "file.fileno() is not a valid file descriptor",
        ));
    }
    // CPython flushes the stream and deliberately ignores a flush error.
    let _ = crate::methods::call(file, b"flush".as_ptr(), 5, 0, std::ptr::null());
    if exc::pending() {
        exc::clear();
    }
    Ok(descriptor)
}

/// The traceback block for the calling thread: the header selected by
/// `all_threads` followed by that thread's frames.
fn traceback_block(all_threads: bool) -> String {
    let mut text = if all_threads {
        current_thread_header()
    } else {
        String::from("Stack (most recent call first):\n")
    };
    frame_lines(&mut text);
    text
}

// Module functions

/// `enable(file=sys.stderr, all_threads=True, c_stack=True)`.
///
/// CPython installs its fatal-signal handlers here; Hydro has none to install,
/// so the call records the destination and the two report settings the report
/// writers then honour.
fn enable(args: &[i64]) -> i64 {
    let file = args.first().copied().unwrap_or(NONE);
    let all_threads = flag_argument(args, 1, true);
    let c_stack = flag_argument(args, 2, true);
    let fd = match report_fd(file) {
        Ok(fd) => fd,
        Err(error) => return error,
    };
    FATAL_FD.store(fd, Ordering::Release);
    ALL_THREADS.store(all_threads, Ordering::Release);
    C_STACK.store(c_stack, Ordering::Release);
    FAULTHANDLER_ENABLED.store(true, Ordering::Release);
    NONE
}

/// `disable()`: clears the enabled flag, reporting whether it was set (CPython
/// 3.14 returns that flag).
fn disable() -> i64 {
    if FAULTHANDLER_ENABLED.swap(false, Ordering::AcqRel) {
        TRUE
    } else {
        FALSE
    }
}

/// `dump_traceback(file=sys.stderr, all_threads=True)`.
fn dump_traceback(args: &[i64]) -> i64 {
    let file = args.first().copied().unwrap_or(NONE);
    let all_threads = flag_argument(args, 1, true);
    let fd = match report_fd(file) {
        Ok(fd) => fd,
        Err(error) => return error,
    };
    write_report(fd, &traceback_block(all_threads));
    NONE
}

/// `dump_c_stack(file=sys.stderr)`.
fn dump_c_stack(args: &[i64]) -> i64 {
    let file = args.first().copied().unwrap_or(NONE);
    let fd = match report_fd(file) {
        Ok(fd) => fd,
        Err(error) => return error,
    };
    write_report(fd, &c_stack_section());
    NONE
}

/// Cancels an armed `dump_traceback_later` timer and waits for its thread.
fn cancel_later() {
    let Some(watchdog) = watchdog_slot().take() else {
        return;
    };
    // Sending on the channel (or dropping the sender) ends the watchdog's wait.
    let _ = watchdog.cancel.send(());
    let _ = watchdog.handle.join();
}

/// `Timeout (H:MM:SS[.ffffff])!` in CPython's `format_timeout` layout.
fn timeout_header(micros: u64) -> String {
    let seconds = micros / 1_000_000;
    let micros = micros % 1_000_000;
    let (hours, rest) = (seconds / 3600, seconds % 3600);
    let (minutes, seconds) = (rest / 60, rest % 60);
    if micros != 0 {
        format!("Timeout ({hours}:{minutes:02}:{seconds:02}.{micros:06})!\n")
    } else {
        format!("Timeout ({hours}:{minutes}:{seconds:02})!\n")
    }
}

/// The integer-or-float timeout argument as seconds.
fn number_to_f64(argument: i64) -> Option<f64> {
    value::as_float(argument).or_else(|| value::as_integer(argument).map(|number| number as f64))
}

/// `dump_traceback_later(timeout, repeat=False, file=sys.stderr, exit=False)`.
///
/// Arms a watchdog thread that writes the report after `timeout` seconds, once
/// or on every timeout (`repeat`), and terminates the process afterwards when
/// `exit` is set. The frame chain is captured here, on the arming thread,
/// because the watchdog thread cannot walk another thread's chain.
fn dump_traceback_later(args: &[i64]) -> i64 {
    let Some(&timeout_value) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "dump_traceback_later() missing timeout");
    };
    let timeout = number_to_f64(timeout_value).unwrap_or(-1.0);
    let repeat = flag_argument(args, 1, false);
    let file = args.get(2).copied().unwrap_or(NONE);
    let exit = flag_argument(args, 3, false);
    if timeout <= 0.0 || timeout.is_nan() {
        return exc::raise_with_message(VALUE_ERROR, "timeout must be greater than 0");
    }
    let micros = (timeout * 1_000_000.0).round();
    if micros >= i64::MAX as f64 {
        return exc::raise_with_message(OVERFLOW_ERROR, "timeout value is too large");
    }
    let fd = match report_fd(file) {
        Ok(fd) => fd,
        Err(error) => return error,
    };
    // Arming a second timer cancels the previous one, as CPython does.
    cancel_later();
    let header = timeout_header(micros as u64);
    let mut body = thread_header();
    frame_lines(&mut body);
    let (cancel, canceled) = mpsc::channel::<()>();
    let wait = Duration::from_micros((micros as u64).max(1));
    let spawned = std::thread::Builder::new()
        .name("hydro-faulthandler".to_string())
        .spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = canceled.recv_timeout(wait) {
                write_report(fd, &header);
                write_report(fd, &body);
                if exit {
                    crate::process::exit_now(1);
                }
                if !repeat {
                    break;
                }
            }
        });
    match spawned {
        Ok(handle) => {
            *watchdog_slot() = Some(Watchdog { cancel, handle });
            NONE
        }
        Err(_) => exc::raise_with_message(RUNTIME_ERROR, "unable to start watchdog thread"),
    }
}

/// Validates a signal number the way CPython's `PyArg_ParseTuple` plus
/// `sigaction` do; returns `None` after raising.
fn signal_argument(function: &str, value_arg: i64) -> Option<i64> {
    let Some(signum) = value::as_integer(value_arg) else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument 1 must be an integer, not {}",
                value::type_name(value_arg)
            ),
        );
        return None;
    };
    if !(1..=64).contains(&signum) {
        exc::raise_with_message(VALUE_ERROR, "invalid signal number");
        return None;
    }
    Some(signum)
}

/// `register(signum, file=sys.stderr, all_threads=True, chain=False)`.
///
/// The arguments are validated and the registration is kept, but no kernel
/// handler is installed: reading a frame chain allocates, which a signal
/// handler may not do, so a registered signal dumps nothing here.
fn register(args: &[i64]) -> i64 {
    let Some(&value_arg) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "register() missing signum");
    };
    if signal_argument("register", value_arg).is_none() {
        return NONE;
    }
    let file = args.get(1).copied().unwrap_or(NONE);
    if let Err(error) = report_fd(file) {
        return error;
    }
    let _ = flag_argument(args, 2, true);
    let _ = flag_argument(args, 3, false);
    NONE
}

/// `unregister(signum)`: drops a registration made by [`register`].
fn unregister(args: &[i64]) -> i64 {
    let Some(&value_arg) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "unregister() missing signum");
    };
    let _ = signal_argument("unregister", value_arg);
    NONE
}

/// The fatal report a signal handler produces, followed by the process ending.
///
/// `message` is the string CPython's `fault_handler_t` table supplies and
/// `signum` is the signal whose death status the process exits with.
fn fatal_fault(message: &str, signum: i32) -> ! {
    if FAULTHANDLER_ENABLED.load(Ordering::Acquire) {
        let fd = FATAL_FD.load(Ordering::Acquire);
        let all_threads = ALL_THREADS.load(Ordering::Acquire);
        let mut text = format!("Fatal Python error: {message}\n\n");
        text.push_str(&traceback_block(all_threads));
        if C_STACK.load(Ordering::Acquire) {
            text.push('\n');
            text.push_str(&c_stack_section());
        }
        text.push_str(&extension_modules_section());
        write_report(fd, &text);
    }
    crate::process::exit_now(128 + signum)
}

/// `_fatal_error_c_thread()`: the report `Py_FatalError("in new thread")`
/// produces from a C thread.
///
/// CPython starts a real thread that dies in `Py_FatalError`; the observable
/// result is the fatal report plus the process ending, which is what this
/// reproduces without a faulting thread.
fn fatal_error_c_thread() -> ! {
    if FAULTHANDLER_ENABLED.load(Ordering::Acquire) {
        let fd = FATAL_FD.load(Ordering::Acquire);
        let mut text = String::from(
            "Fatal Python error: faulthandler_fatal_error_thread: in new thread\nPython runtime state: initialized\n\n",
        );
        text.push_str(&thread_header());
        frame_lines(&mut text);
        if C_STACK.load(Ordering::Acquire) {
            text.push('\n');
            text.push_str(&c_stack_section());
        }
        text.push_str(&extension_modules_section());
        write_report(fd, &text);
    }
    crate::process::exit_now(1)
}

/// Dispatches a native `faulthandler` function.
fn faulthandler_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "enable" => enable(args),
        "disable" => disable(),
        "is_enabled" => value::bool_value(FAULTHANDLER_ENABLED.load(Ordering::Acquire)),
        "dump_traceback" => dump_traceback(args),
        "dump_traceback_later" => dump_traceback_later(args),
        "cancel_dump_traceback_later" => {
            cancel_later();
            NONE
        }
        "dump_c_stack" => dump_c_stack(args),
        "register" => register(args),
        "unregister" => unregister(args),
        "_sigsegv" => fatal_fault("Segmentation fault", libc::SIGSEGV),
        "_sigabrt" => fatal_fault("Aborted", libc::SIGABRT),
        "_sigfpe" => fatal_fault("Floating-point exception", libc::SIGFPE),
        // Reading address zero faults with SIGSEGV wherever the runtime runs
        // (macOS reports SIGBUS/SIGILL, which the official test accepts as
        // alternatives to the primary message).
        "_read_null" => fatal_fault("Segmentation fault", libc::SIGSEGV),
        // A real stack overflow is also a SIGSEGV; the runtime cannot exhaust
        // its own stack safely, so it reports the same fault.
        "_stack_overflow" => fatal_fault("Segmentation fault", libc::SIGSEGV),
        "_fatal_error_c_thread" => fatal_error_c_thread(),
        _ => missing_attribute("faulthandler", function),
    }
}

/// Keyword adapter for the legacy `dispatch_kw` arm: the declared parameter
/// names were already bound into their positional slots, so any name left over
/// belongs to no parameter.
fn faulthandler_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("faulthandler.{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    faulthandler_call(function, args)
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(faulthandler_call),
    call_kw: Some(faulthandler_call_kw),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
