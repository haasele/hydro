//! `subprocess` stdlib module spec.

use super::super::prelude::*;

/// `subprocess`: external command execution.
///
/// `run` returns a `CompletedProcess` namespace and `Popen` a native process
/// object; the `_popen_*` entries are the internal methods of that object and
/// are not part of the Python-visible module API.
pub static SUBPROCESS: ModuleSpec = ModuleSpec {
    name: "subprocess",
    functions: &[
        kw(
            "run",
            1,
            12,
            Type::Any,
            &[
                "args",
                "stdin",
                "input",
                "stdout",
                "stderr",
                "capture_output",
                "text",
                "cwd",
                "timeout",
                "check",
                "env",
                "universal_newlines",
            ],
        ),
        // `text=True` switches the captured result from `bytes` to `str`.
        kw(
            "check_output",
            1,
            10,
            Type::Any,
            &[
                "args", "stdin", "input", "stderr", "cwd", "timeout", "text", "env", "encoding",
                "errors",
            ],
        ),
        // CPython-private relaunch helpers; Hydro starts with no interpreter
        // flags, so the default environment needs no regenerated arguments.
        f("_args_from_interpreter_flags", 0, 0, Type::List),
        f("_optim_args_from_interpreter_flags", 0, 0, Type::List),
        kw(
            "check_call",
            1,
            9,
            Type::Int,
            &[
                "args", "stdin", "stdout", "stderr", "shell", "timeout", "cwd", "env", "text",
            ],
        ),
        f("_cleanup", 0, 0, Type::None),
        // `call(*popenargs, timeout=None, **kwargs)` runs the command and
        // returns its exit status; the accepted names mirror `run`'s.
        kw(
            "call",
            1,
            9,
            Type::Int,
            &[
                "args", "stdin", "stdout", "stderr", "shell", "timeout", "cwd", "env", "text",
            ],
        ),
        // `Popen(args, cwd=None, stdout=None, stderr=None, text=None,
        // env=None, close_fds=True, start_new_session=False, stdin=None,
        // encoding=None, errors=None, preexec_fn=None)`: the trailing names
        // are keyword-only in CPython and declared so call sites bind. The
        // runtime consumes `close_fds`/`start_new_session`; `stdin`,
        // `encoding`, `errors` and `preexec_fn` are accepted for signature
        // compatibility.
        kw(
            "Popen",
            1,
            16,
            Type::Any,
            &[
                "args",
                "cwd",
                "stdout",
                "stderr",
                "text",
                "env",
                "close_fds",
                "start_new_session",
                "stdin",
                "encoding",
                "errors",
                "preexec_fn",
                "bufsize",
                "shell",
                "executable",
                "universal_newlines",
            ],
        ),
        kw("_popen_wait", 1, 2, Type::Int, &["self", "timeout"]),
        f("_popen_poll", 1, 1, Type::Int),
        f("_popen_terminate", 1, 1, Type::None),
        f("_popen_kill", 1, 1, Type::None),
        f("_popen_enter", 1, 1, Type::Any),
        f("_popen_exit", 1, 4, Type::Bool),
    ],
    constants: &[
        c("CalledProcessError", Type::Any),
        c("TimeoutExpired", Type::Any),
        c("SubprocessError", Type::Any),
        c("PIPE", Type::Int),
        c("STDOUT", Type::Int),
        c("DEVNULL", Type::Int),
    ],
};
