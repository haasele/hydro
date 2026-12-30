//! `_signal` stdlib module spec.

use super::super::prelude::*;

/// `_signal`: the C accelerator behind `signal`. All functions are
/// positional-only, as in CPython's C module; `SIGRTMIN`/`SIGRTMAX`/`NSIG` are
/// computed by the runtime, and `ItimerError` is an exception class.
pub static _SIGNAL: ModuleSpec = ModuleSpec {
    name: "_signal",
    functions: &[
        f("signal", 2, 2, Type::Any),
        f("getsignal", 1, 1, Type::Any),
        f("raise_signal", 1, 1, Type::None),
        f("strsignal", 1, 1, Type::Any),
        f("valid_signals", 0, 0, Type::Set),
        f("pthread_sigmask", 2, 2, Type::Set),
        // `sigwait(sigset)`: blocks until a signal from the set arrives and
        // returns its number.
        f("sigwait", 1, 1, Type::Int),
        f("alarm", 1, 1, Type::Int),
        f("pause", 0, 0, Type::None),
        f("setitimer", 2, 3, Type::Tuple),
        f("getitimer", 1, 1, Type::Tuple),
        f("siginterrupt", 2, 2, Type::None),
        kw("set_wakeup_fd", 1, 2, Type::Int, &["fd", "warn_on_full_buffer"]),
        // `sigpending()`: the set of signals pending delivery to the thread.
        f("sigpending", 0, 0, Type::Set),
        // `default_int_handler(signum, frame)` always raises
        // `KeyboardInterrupt`, so it never returns.
        f("default_int_handler", 2, 2, Type::Never),
    ],
    constants: &[
        c("SIGHUP", Type::Int),
        c("SIGINT", Type::Int),
        c("SIGQUIT", Type::Int),
        c("SIGILL", Type::Int),
        c("SIGTRAP", Type::Int),
        c("SIGABRT", Type::Int),
        c("SIGIOT", Type::Int),
        c("SIGBUS", Type::Int),
        c("SIGFPE", Type::Int),
        c("SIGKILL", Type::Int),
        c("SIGUSR1", Type::Int),
        c("SIGSEGV", Type::Int),
        c("SIGUSR2", Type::Int),
        c("SIGPIPE", Type::Int),
        c("SIGALRM", Type::Int),
        c("SIGTERM", Type::Int),
        c("SIGSTKFLT", Type::Int),
        c("SIGCHLD", Type::Int),
        c("SIGCLD", Type::Int),
        c("SIGCONT", Type::Int),
        c("SIGSTOP", Type::Int),
        c("SIGTSTP", Type::Int),
        c("SIGTTIN", Type::Int),
        c("SIGTTOU", Type::Int),
        c("SIGURG", Type::Int),
        c("SIGXCPU", Type::Int),
        c("SIGXFSZ", Type::Int),
        c("SIGVTALRM", Type::Int),
        c("SIGPROF", Type::Int),
        c("SIGWINCH", Type::Int),
        c("SIGIO", Type::Int),
        c("SIGPOLL", Type::Int),
        c("SIGPWR", Type::Int),
        c("SIGSYS", Type::Int),
        c("SIG_DFL", Type::Int),
        c("SIG_IGN", Type::Int),
        c("SIG_BLOCK", Type::Int),
        c("SIG_UNBLOCK", Type::Int),
        c("SIG_SETMASK", Type::Int),
        c("ITIMER_REAL", Type::Int),
        c("ITIMER_VIRTUAL", Type::Int),
        c("ITIMER_PROF", Type::Int),
        c("SIGRTMIN", Type::Int),
        c("SIGRTMAX", Type::Int),
        c("NSIG", Type::Int),
        c("ItimerError", Type::Any),
    ],
};
