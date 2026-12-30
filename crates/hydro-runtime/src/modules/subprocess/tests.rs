#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::encode_int;

fn int(n: i64) -> i64 {
    encode_int(n).expect("representable")
}

fn text(value: &str) -> i64 {
    value::str_alloc(value.to_string())
}

fn seq(items: &[&str]) -> i64 {
    value::list_new(items.iter().map(|item| text(item)).collect())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn attr(namespace: i64, name: &str) -> Option<i64> {
    value::as_namespace(namespace)?
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| *value)
}

fn clear_error() {
    if exc::pending() {
        exc::clear();
    }
}

fn run_ok(argv: &[&str]) -> i64 {
    exc::init();
    // Capture both streams: the default inherits the test process fds.
    let result = call("run", &[seq(argv), NONE, NONE, NONE, NONE, value::TRUE]);
    assert!(!exc::pending(), "run failed unexpectedly");
    result
}

#[test]
fn run_captures_text_and_bytes() {
    let result = run_ok(&["/bin/echo", "hello"]);
    assert_eq!(
        value::as_bytes(attr(result, "stdout").expect("stdout")).expect("bytes"),
        b"hello\n"
    );
    assert_eq!(
        value::as_integer(attr(result, "returncode").expect("code")),
        Some(0)
    );
    assert_eq!(
        value::as_bytes(attr(result, "stderr").expect("stderr")).expect("bytes"),
        b""
    );

    // text=True decodes the captured output.
    exc::init();
    let result = call(
        "run",
        &[
            seq(&["/bin/echo", "hi"]),
            NONE,
            NONE,
            NONE,
            NONE,
            value::TRUE,
            value::TRUE,
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(attr(result, "stdout").expect("stdout")),
        Some("hi\n")
    );
}

#[test]
fn run_merges_stderr_into_stdout_pipe() {
    exc::init();
    let result = call(
        "run",
        &[
            seq(&["/bin/sh", "-c", "echo out; echo err >&2"]),
            NONE,
            NONE,
            int(PIPE),
            int(STDOUT),
        ],
    );
    assert!(!exc::pending());
    let stdout = value::as_bytes(attr(result, "stdout").expect("stdout")).expect("bytes");
    assert!(contains(stdout, b"out"));
    assert!(contains(stdout, b"err"));
    assert_eq!(attr(result, "stderr"), Some(NONE));
}

#[test]
fn run_reports_check_failures_and_timeouts() {
    exc::init();
    call(
        "run",
        &[
            seq(&["/bin/sh", "-c", "exit 3"]),
            NONE,
            NONE,
            NONE,
            NONE,
            value::FALSE,
            value::FALSE,
            NONE,
            NONE,
            value::TRUE,
        ],
    );
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    clear_error();

    exc::init();
    call(
        "run",
        &[
            seq(&["/bin/sh", "-c", "sleep 5"]),
            NONE,
            NONE,
            NONE,
            NONE,
            value::FALSE,
            value::FALSE,
            NONE,
            value::float_new(0.05),
        ],
    );
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    clear_error();
}

#[test]
fn run_honours_cwd_env_and_devnull() {
    exc::init();
    let env = value::dict_new(vec![(text("HYDRO_CHILD_VALUE"), text("ok"))]);
    let result = call(
        "run",
        &[
            seq(&["/bin/sh", "-c", "printf %s \"$HYDRO_CHILD_VALUE\""]),
            NONE,
            NONE,
            int(DEVNULL),
            int(DEVNULL),
            value::FALSE,
            value::FALSE,
            NONE,
            NONE,
            value::FALSE,
            env,
        ],
    );
    assert!(!exc::pending());
    assert_eq!(attr(result, "stdout"), Some(NONE));
    assert_eq!(
        value::as_integer(attr(result, "returncode").expect("code")),
        Some(0)
    );

    exc::init();
    let result = call(
        "run",
        &[
            seq(&["/bin/sh", "-c", "pwd"]),
            NONE,
            NONE,
            int(PIPE),
            NONE,
            value::FALSE,
            value::TRUE,
            text("/tmp"),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(attr(result, "stdout").expect("stdout")),
        Some("/tmp\n")
    );
}

#[test]
fn check_output_returns_stdout_and_checks_status() {
    exc::init();
    let output = call("check_output", &[seq(&["/bin/echo", "bytes"])]);
    assert!(!exc::pending());
    assert_eq!(value::as_bytes(output).expect("bytes"), b"bytes\n");

    exc::init();
    let output = call(
        "check_output",
        &[
            seq(&["/bin/echo", "text"]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            value::TRUE,
        ],
    );
    assert!(!exc::pending());
    assert_eq!(value::as_str(output), Some("text\n"));

    exc::init();
    call("check_output", &[seq(&["/bin/sh", "-c", "exit 7"])]);
    assert_eq!(exc::pending_tag(), i64::from(RUNTIME_ERROR));
    clear_error();
}

#[test]
fn rejects_malformed_arguments() {
    exc::init();
    call("run", &[int(1)]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    clear_error();

    exc::init();
    call("run", &[value::list_new(Vec::new())]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    clear_error();

    exc::init();
    call("run", &[seq(&["/bin/echo"]), int(STDOUT)]);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    clear_error();

    exc::init();
    call(
        "check_output",
        &[seq(&["/bin/echo"]), int(PIPE), text("input")],
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    clear_error();
}

#[test]
fn popen_wait_poll_and_signal() {
    exc::init();
    let process = call("Popen", &[seq(&["/bin/sh", "-c", "exit 3"])]);
    assert!(!exc::pending());
    assert!(value::as_instance(process).is_some());
    assert!(value::as_integer(value::instance_attr(process, "pid").expect("pid")).is_some());
    assert_eq!(value::as_integer(call("_popen_wait", &[process])), Some(3));
    // Wait records the code; a second call answers without reaping.
    assert_eq!(value::as_integer(call("_popen_wait", &[process])), Some(3));
    assert_eq!(value::as_integer(call("_popen_poll", &[process])), Some(3));
    assert_eq!(call("_popen_terminate", &[process]), NONE);
    assert!(!exc::pending());

    // poll on a live process returns None, then reaps after exit.
    exc::init();
    let process = call("Popen", &[seq(&["/bin/sh", "-c", "sleep 0.2; exit 4"])]);
    assert!(!exc::pending());
    let polled = call("_popen_poll", &[process]);
    // The child may already have exited on a loaded machine.
    if polled == NONE {
        assert_eq!(value::as_integer(call("_popen_wait", &[process])), Some(4));
    } else {
        assert_eq!(value::as_integer(polled), Some(4));
        assert_eq!(value::as_integer(call("_popen_wait", &[process])), Some(4));
    }
    assert!(!exc::pending());
}

#[test]
fn popen_accepts_declared_keywords_and_executable_override() {
    // The keyword binder used by dynamic calls and `functools.partial`
    // must map `stdout` into slot 2; the native function then spawns with
    // the inherited stdout instead of rejecting the keyword.
    exc::init();
    let args = [seq(&["/bin/true"])];
    let stdout = value::str_alloc("stdout".to_string());
    let pipe = int(PIPE);
    let keywords = [stdout, pipe];
    let process = crate::modules::call_native_kw(
        "subprocess",
        "Popen",
        args.len(),
        args.as_ptr(),
        1,
        keywords.as_ptr(),
    );
    assert!(
        !exc::pending(),
        "Popen(stdout=PIPE) failed: {}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(wait_bounded(process), Some(0));

    // `executable=` replaces the program path; the original args[0] is
    // not required to exist.
    let mut slots = vec![NONE; 15];
    slots[0] = seq(&["/nonexistent/hydro-stdin", "-c", "exit 0"]);
    slots[14] = value::str_alloc("/bin/sh".to_string());
    exc::init();
    let process = call("Popen", &slots);
    assert!(
        !exc::pending(),
        "Popen(executable=...) failed: {}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(wait_bounded(process), Some(0));
}

#[test]
fn popen_kill_reports_signal() {
    exc::init();
    let process = call("Popen", &[seq(&["/bin/sh", "-c", "sleep 5"])]);
    assert!(!exc::pending());
    assert_eq!(call("_popen_kill", &[process]), NONE);
    let code = value::as_integer(call("_popen_wait", &[process])).expect("code");
    assert!(
        code < 0,
        "signal-terminated child reports a negative code: {code}"
    );
    assert!(!exc::pending());
}

#[test]
fn popen_records_close_fds_keyword_slot() {
    exc::init();
    // Slot 6 of the Popen argument layout is `close_fds`; an omitted
    // slot defaults to True, and an explicit falsy value is recorded.
    let process = call("Popen", &[seq(&["/bin/true"])]);
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(process, "close_fds"),
        Some(value::TRUE)
    );
    let _ = call("_popen_wait", &[process]);

    exc::init();
    let process = call(
        "Popen",
        &[
            seq(&["/bin/true"]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            value::FALSE,
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(process, "close_fds"),
        Some(value::FALSE)
    );
    let _ = call("_popen_wait", &[process]);
    assert!(!exc::pending());
}

#[test]
fn popen_rejects_bad_instance() {
    exc::init();
    call("_popen_wait", &[NONE]);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    clear_error();
}

#[cfg(unix)]
#[test]
fn popen_start_new_session_starts_a_new_session() {
    // `sh` reads its own `/proc/self/stat` (field 6 is the session id)
    // and writes the value to `$1`.
    const SESSION_SCRIPT: &str =
        "read _pid _comm _state _ppid _pgrp session _rest < /proc/self/stat; \
         echo \"$session\" > \"$1\"";

    fn session_path(tag: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!("hydro-popen-{tag}-{}-{nanos}", std::process::id()))
            .to_string_lossy()
            .into_owned()
    }

    fn child_session(tag: &str, start_new_session: bool) -> (i64, i64) {
        let path = session_path(tag);
        let argv = vec!["/bin/sh", "-c", SESSION_SCRIPT, "sh", path.as_str()];
        let mut args = vec![seq(&argv), NONE, NONE, NONE, NONE, NONE, NONE];
        if start_new_session {
            args.push(value::TRUE);
        }
        exc::init();
        let process = call("Popen", &args);
        assert!(
            !exc::pending(),
            "Popen failed: {}",
            value::to_string(exc::pending_value())
        );
        let pid =
            value::as_integer(value::instance_attr(process, "pid").expect("pid")).expect("pid");
        let code = value::as_integer(call("_popen_wait", &[process])).expect("exit code");
        assert_eq!(code, 0, "child failed");
        let session = std::fs::read_to_string(&path)
            .expect("child records its session id")
            .trim()
            .parse::<i64>()
            .expect("session id");
        let _ = std::fs::remove_file(&path);
        (pid, session)
    }

    // Without the flag the child stays in the caller's session.
    let (_, inherited) = child_session("inherit", false);
    // SAFETY: `getsid(0)` only reads the calling thread's session id.
    let parent = i64::from(unsafe { libc::getsid(0) });
    assert_eq!(inherited, parent);

    // `setsid` makes the child a session leader, so its session id is its
    // own pid — and therefore differs from the parent's session.
    let (pid, session) = child_session("new", true);
    assert_eq!(session, pid, "the child must lead its own session");
    assert_ne!(session, parent, "the child session must be new");
}

/// Waits for `process` with a deadline so a redirection bug shows up as a
/// failed assertion instead of a hung test run.
fn wait_bounded(process: i64) -> Option<i64> {
    let code = call("_popen_wait", &[process, value::float_new(5.0)]);
    assert!(
        !exc::pending(),
        "Popen.wait failed: {}",
        value::to_string(exc::pending_value())
    );
    value::as_integer(code)
}

#[test]
fn popen_applies_stdin_redirection() {
    // `read` fails on EOF or on an unreadable descriptor, so the child
    // reports 7 whenever its stdin is `/dev/null` or a closed pipe.
    const READ_SCRIPT: &str = "if read x; then exit 1; else exit 7; fi";

    exc::init();
    // Slot 8 is `stdin`; DEVNULL opens the null device.
    let process = call(
        "Popen",
        &[
            seq(&["/bin/sh", "-c", READ_SCRIPT]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            int(DEVNULL),
        ],
    );
    assert!(!exc::pending(), "Popen(DEVNULL) failed");
    assert_eq!(wait_bounded(process), Some(7));

    exc::init();
    // PIPE exposes a writable parent handle (`p.stdin`); closing it gives
    // the child EOF instead of blocking forever.
    let process = call(
        "Popen",
        &[
            seq(&["/bin/sh", "-c", READ_SCRIPT]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            int(PIPE),
        ],
    );
    assert!(!exc::pending(), "Popen(PIPE) failed");
    let handle = value::instance_attr(process, "stdin").expect("p.stdin");
    value::as_file(handle).expect("pipe file").close();
    assert_eq!(wait_bounded(process), Some(7));

    exc::init();
    // `stdin=STDOUT` has no meaning (CPython rejects it too).
    call(
        "Popen",
        &[
            seq(&["/bin/true"]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            int(STDOUT),
        ],
    );
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    clear_error();

    exc::init();
    // `stdin=PIPE` composes with `stdout`/`stderr` redirection.
    let process = call(
        "Popen",
        &[
            seq(&["/bin/sh", "-c", "echo out; echo err >&2"]),
            NONE,
            int(PIPE),
            int(PIPE),
            NONE,
            NONE,
            NONE,
            NONE,
            int(PIPE),
        ],
    );
    assert!(!exc::pending(), "Popen with piped stdio failed");
    assert_eq!(wait_bounded(process), Some(0));
}

#[test]
fn popen_records_text_encoding_and_errors() {
    fn popen_with(slots: &mut Vec<i64>) -> i64 {
        slots.resize(12, NONE);
        exc::init();
        let process = call("Popen", slots.as_slice());
        assert!(
            !exc::pending(),
            "Popen failed: {}",
            value::to_string(exc::pending_value())
        );
        process
    }

    // Defaults: no text mode, no encoding, no errors, no stdin handle.
    let process = popen_with(&mut vec![seq(&["/bin/true"])]);
    assert_eq!(
        value::instance_attr(process, "text_mode"),
        Some(value::FALSE)
    );
    assert_eq!(value::instance_attr(process, "encoding"), Some(NONE));
    assert_eq!(value::instance_attr(process, "errors"), Some(NONE));
    assert_eq!(value::instance_attr(process, "stdin"), Some(NONE));
    let _ = wait_bounded(process);

    // Slot 9/10: `encoding='utf-8', errors='strict'` turn text mode on.
    let process = popen_with(&mut vec![
        seq(&["/bin/true"]),
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        text("utf-8"),
        text("strict"),
    ]);
    assert_eq!(
        value::instance_attr(process, "text_mode"),
        Some(value::TRUE)
    );
    assert_eq!(
        value::as_str(value::instance_attr(process, "encoding").expect("encoding")),
        Some("utf-8")
    );
    assert_eq!(
        value::as_str(value::instance_attr(process, "errors").expect("errors")),
        Some("strict")
    );
    let _ = wait_bounded(process);

    // Slot 4: `text=True` alone implies the runtime's UTF-8 text path.
    let process = popen_with(&mut vec![
        seq(&["/bin/true"]),
        NONE,
        NONE,
        NONE,
        value::TRUE,
    ]);
    assert_eq!(
        value::instance_attr(process, "text_mode"),
        Some(value::TRUE)
    );
    assert_eq!(
        value::as_str(value::instance_attr(process, "encoding").expect("encoding")),
        Some("utf-8")
    );
    assert_eq!(value::instance_attr(process, "errors"), Some(NONE));
    let _ = wait_bounded(process);

    // An empty codec name is falsy in CPython, so it keeps binary mode.
    let process = popen_with(&mut vec![
        seq(&["/bin/true"]),
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        NONE,
        text(""),
    ]);
    assert_eq!(
        value::instance_attr(process, "text_mode"),
        Some(value::FALSE)
    );
    assert_eq!(
        value::as_str(value::instance_attr(process, "encoding").expect("encoding")),
        Some("")
    );
    let _ = wait_bounded(process);
}

#[test]
fn popen_rejects_preexec_fn() {
    exc::init();
    // Slot 11 is `preexec_fn`; a Python hook cannot run between `fork`
    // and `exec`, so a supplied one is reported instead of ignored.
    call(
        "Popen",
        &[
            seq(&["/bin/true"]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            value::native_function_new("test", "preexec_hook", 0),
        ],
    );
    assert_eq!(exc::pending_tag(), i64::from(NOT_IMPLEMENTED_ERROR));
    clear_error();

    // An explicit `None` is the default and spawns normally.
    exc::init();
    let process = call(
        "Popen",
        &[
            seq(&["/bin/true"]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
        ],
    );
    assert!(!exc::pending(), "Popen(preexec_fn=None) failed");
    let _ = wait_bounded(process);
}

#[test]
fn call_returns_the_exit_status() {
    exc::init();
    assert_eq!(call("call", &[seq(&["/bin/sh", "-c", "exit 0"])]), int(0));
    assert_eq!(call("call", &[seq(&["/bin/sh", "-c", "exit 3"])]), int(3));
    assert!(!exc::pending(), "call raised");
}

#[cfg(unix)]
#[test]
fn call_reports_negative_signal_status() {
    exc::init();
    // SIGKILL is uncatchable, so the status is exactly `-SIGKILL`.
    let status = call("call", &[seq(&["/bin/sh", "-c", "kill -KILL $$"])]);
    assert!(!exc::pending(), "call raised");
    assert_eq!(value::as_integer(status), Some(-i64::from(libc::SIGKILL)));
}

#[test]
fn check_call_returns_zero_or_raises_called_process_error() {
    exc::init();
    let ok = call("check_call", &[seq(&["/bin/sh", "-c", "exit 0"])]);
    assert!(!exc::pending(), "check_call raised on success");
    assert_eq!(value::as_integer(ok), Some(0));

    let failed = call("check_call", &[seq(&["/bin/sh", "-c", "exit 7"])]);
    assert_eq!(failed, NONE);
    let error = exc::pending_value();
    assert_eq!(
        value::instance_class_value(error),
        Some(called_process_error_class())
    );
    assert_eq!(
        value::instance_attr(error, "returncode").and_then(value::as_integer),
        Some(7)
    );
    let command = value::instance_attr(error, "cmd").expect("cmd");
    let words = value::as_list(command).expect("cmd list");
    assert_eq!(
        words
            .iter()
            .map(|word| value::as_str(*word).unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["/bin/sh", "-c", "exit 7"]
    );
    assert_eq!(value::instance_attr(error, "output"), Some(NONE));
    assert_eq!(value::instance_attr(error, "stderr"), Some(NONE));
    assert_eq!(
        value::exception_data(error).map(|data| data.msg.as_str()),
        Some("Command '['/bin/sh', '-c', 'exit 7']' returned non-zero exit status 7.")
    );
    exc::clear();

    // `shell=True` routes through `/bin/sh -c` like `call`.
    let failed = call(
        "check_call",
        &[text("exit 3"), NONE, NONE, NONE, value::TRUE],
    );
    assert_eq!(failed, NONE);
    let command = value::instance_attr(exc::pending_value(), "cmd").expect("cmd");
    assert_eq!(
        value::as_list(command)
            .expect("cmd list")
            .iter()
            .map(|word| value::as_str(*word).unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["/bin/sh", "-c", "exit 3"]
    );
    exc::clear();
}

#[test]
fn cleanup_is_a_noop() {
    exc::init();
    assert_eq!(call("_cleanup", &[]), NONE);
    assert!(!exc::pending());
}

#[test]
fn call_runs_through_the_shell() {
    exc::init();
    // A string command is handed to `sh -c`.
    let status = call("call", &[text("exit 4"), NONE, NONE, NONE, value::TRUE]);
    assert!(!exc::pending(), "shell call raised");
    assert_eq!(value::as_integer(status), Some(4));

    // A sequence command keeps its arguments after the `-c` script.
    let status = call(
        "call",
        &[seq(&["echo", "hi"]), NONE, NONE, NONE, value::TRUE],
    );
    assert!(!exc::pending(), "shell list call raised");
    assert_eq!(value::as_integer(status), Some(0));
}

#[test]
fn call_drains_piped_streams() {
    exc::init();
    let status = call(
        "call",
        &[
            seq(&["/bin/sh", "-c", "echo out; echo err 1>&2"]),
            NONE,
            int(PIPE),
            int(STDOUT),
        ],
    );
    assert!(!exc::pending(), "piped call raised");
    assert_eq!(value::as_integer(status), Some(0));

    // DEVNULL for both streams spawns normally too.
    let status = call(
        "call",
        &[
            seq(&["/bin/echo", "hi"]),
            int(DEVNULL),
            int(DEVNULL),
            int(DEVNULL),
        ],
    );
    assert!(!exc::pending(), "devnull call raised");
    assert_eq!(value::as_integer(status), Some(0));
}

#[test]
fn call_honours_env() {
    exc::init();
    let env = value::dict_new(vec![(text("HYDRO_CALL_ENV"), text("yes"))]);
    let status = call(
        "call",
        &[
            seq(&["/bin/sh", "-c", "test \"$HYDRO_CALL_ENV\" = yes"]),
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            NONE,
            env,
        ],
    );
    assert!(!exc::pending(), "env call raised");
    assert_eq!(value::as_integer(status), Some(0));
}

#[test]
fn call_validates_its_arguments() {
    exc::init();
    // Missing `args`.
    assert_eq!(call("call", &[]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(TYPE_ERROR));
    clear_error();

    // `stdin` must not select STDOUT.
    assert_eq!(call("call", &[seq(&["/bin/true"]), int(STDOUT)]), NONE);
    assert_eq!(exc::pending_tag(), i64::from(VALUE_ERROR));
    clear_error();

    // A cwd that does not exist surfaces as the spawn OSError.
    let missing = text("/hydro-nonexistent-call-cwd");
    assert_eq!(
        call(
            "call",
            &[seq(&["/bin/true"]), NONE, NONE, NONE, NONE, NONE, missing,],
        ),
        NONE
    );
    assert_eq!(
        exc::pending_tag(),
        i64::from(crate::exc::FILE_NOT_FOUND_ERROR)
    );
    clear_error();
}
