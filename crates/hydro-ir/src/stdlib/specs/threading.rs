//! `threading` stdlib module spec.

use super::super::prelude::*;

pub static THREADING: ModuleSpec = ModuleSpec {
    name: "threading",
    functions: &[
        // `Thread(group=None, target=None, name=None, args=(), kwargs=None,
        // *, daemon=None, context=None)`: Hydro uses a reduced slot layout
        // (`target`, `args`, `name`, `daemon`, `kwargs`, `context`) so
        // existing callers keep their positional order while `kwargs` can be
        // bound by name and merged onto the target invocation and `context`
        // selects the `contextvars.Context` the body runs in. Every slot
        // defaults to `None`, so `Thread()` is valid.
        kw(
            "Thread",
            0,
            6,
            Type::Any,
            &["target", "args", "name", "daemon", "kwargs", "context"],
        ),
        // `Timer(interval, function, args=None, kwargs=None)`: a Thread
        // subclass whose `run` waits for the interval and then calls the
        // target unless `cancel()` set the finished event first.
        kw(
            "Timer",
            2,
            4,
            Type::Any,
            &["interval", "function", "args", "kwargs"],
        ),
        kw_dynamic(
            "_timer_init",
            1,
            5,
            Type::None,
            &["self", "interval", "function", "args", "kwargs"],
        ),
        f("_timer_run", 1, 1, Type::None),
        f("_timer_cancel", 1, 1, Type::None),
        f("Lock", 0, 0, Type::Any),
        f("RLock", 0, 0, Type::Any),
        // The pure-Python reentrant lock class CPython exposes as
        // `threading._PyRLock` (the fallback when `_thread.RLock` is absent).
        f("_PyRLock", 0, 0, Type::Any),
        // The C reentrant lock class exposed as `threading._CRLock`.
        f("_CRLock", 0, 0, Type::Any),
        f("Event", 0, 0, Type::Any),
        // `Semaphore(value=1)`/`BoundedSemaphore(value=1)`: the value is the
        // cached class, while module calls lower here and construct through
        // it. The `_semaphore_*` entries are the class's native method bodies
        // and property getters.
        kw("Semaphore", 0, 1, Type::Any, &["value"]),
        kw("BoundedSemaphore", 0, 1, Type::Any, &["value"]),
        kw_dynamic("_semaphore_init", 1, 2, Type::None, &["self", "value"]),
        kw_dynamic(
            "_semaphore_bounded_init",
            1,
            2,
            Type::None,
            &["self", "value"],
        ),
        kw_dynamic(
            "_semaphore_acquire",
            1,
            3,
            Type::Bool,
            &["self", "blocking", "timeout"],
        ),
        kw_dynamic("_semaphore_release", 1, 2, Type::None, &["self", "n"]),
        f("_semaphore_enter", 1, 1, Type::Bool),
        f("_semaphore_exit", 1, 4, Type::None),
        f("_semaphore_value", 1, 1, Type::Int),
        f("_semaphore_initial", 1, 1, Type::Int),
        f("_semaphore_repr", 1, 1, Type::Str),
        // `Thread()` with no target runs an empty body, exactly like the
        // no-op `run` CPython installs when `target is None`.
        f("_thread_noop", 0, 0, Type::None),
        // `threading.Thread`'s class-valued native method bodies. `__init__`
        // decodes the reduced constructor slots; `join` accepts its timeout
        // by keyword like CPython.
        kw(
            "_thread_init",
            1,
            7,
            Type::None,
            &["self", "target", "args", "name", "daemon", "kwargs", "context"],
        ),
        f("_thread_run", 1, 1, Type::None),
        f("_thread_start", 1, 1, Type::None),
        kw("_thread_join", 1, 2, Type::None, &["self", "timeout"]),
        f("_thread_is_alive", 1, 1, Type::Bool),
        f("_thread_get_name", 1, 1, Type::Str),
        f("_thread_set_name", 2, 2, Type::None),
        f("_thread_get_daemon", 1, 1, Type::Bool),
        f("_thread_set_daemon", 2, 2, Type::None),
        f("_thread_get_ident", 1, 1, Type::Any),
        f("_thread_get_native_id", 1, 1, Type::Any),
        // `threading.excepthook(args)` and its saved original: the callable
        // hook invoked for an uncaught worker exception. The default reports
        // through the runtime's exception printer.
        f("excepthook", 1, 1, Type::None),
        f("__excepthook__", 1, 1, Type::None),
        // `Barrier(parties, action=None, timeout=None)`: the value is the
        // cached class, while module calls lower here and construct through
        // it. The `_barrier_*` entries are the class's native method bodies
        // and property getters; native calls are validated against this table.
        kw(
            "Barrier",
            1,
            3,
            Type::Any,
            &["parties", "action", "timeout"],
        ),
        f("_barrier_init", 1, 4, Type::None),
        f("_barrier_wait", 1, 2, Type::Int),
        f("_barrier_reset", 1, 1, Type::None),
        f("_barrier_abort", 1, 1, Type::None),
        f("_barrier_parties", 1, 1, Type::Int),
        f("_barrier_n_waiting", 1, 1, Type::Int),
        f("_barrier_broken", 1, 1, Type::Bool),
        // `Condition(lock=None)`: a native class with a real lock and a
        // waiter list; the `_condition_*` entries are its method bodies.
        kw("Condition", 0, 1, Type::Any, &["lock"]),
        kw_dynamic("_condition_init", 1, 2, Type::None, &["self", "lock"]),
        f("_condition_acquire", 1, 3, Type::Any),
        f("_condition_release", 1, 1, Type::None),
        f("_condition_enter", 1, 1, Type::Any),
        f("_condition_exit", 1, 4, Type::Any),
        kw_dynamic("_condition_wait", 1, 2, Type::Any, &["self", "timeout"]),
        kw_dynamic(
            "_condition_wait_for",
            2,
            3,
            Type::Any,
            &["self", "predicate", "timeout"],
        ),
        kw_dynamic("_condition_notify", 1, 2, Type::None, &["self", "n"]),
        f("_condition_notify_all", 1, 1, Type::None),
        f("_condition_is_owned", 1, 1, Type::Bool),
        f("_condition_repr", 1, 1, Type::Str),
        f("get_ident", 0, 0, Type::Int),
        f("active_count", 0, 0, Type::Int),
        // `enumerate()`: the live `Thread` objects, main thread first.
        f("enumerate", 0, 0, Type::List),
        // `current_thread()`/`main_thread()`: `Thread` objects representing the
        // running and the interpreter's main thread.
        f("current_thread", 0, 0, Type::Any),
        f("main_thread", 0, 0, Type::Any),
        f("_threadbase_init", 1, 4, Type::None),
        f("_threadbase_start", 1, 1, Type::None),
        kw("_threadbase_join", 1, 2, Type::None, &["self", "timeout"]),
        f("_threadbase_is_alive", 1, 1, Type::Bool),
        f("_threadbase_run", 1, 1, Type::None),
        // `stack_size([size])`: with no argument, the stack size used for
        // threads created from now on (`0` means the platform default); with
        // an argument, sets it and returns the previous value. `size` must be
        // `0` or at least `PTHREAD_STACK_MIN`.
        f("stack_size", 0, 1, Type::Int),
        // `threading.settrace(func)`/`setprofile(func)`: install the
        // per-thread trace/profile hooks. They exist for imports; Hydro has
        // no trace callback machinery.
        f("settrace", 1, 1, Type::None),
        f("setprofile", 1, 1, Type::None),
        // `_register_atexit(func, *arg, **kwargs)`: CPython's internal
        // pre-shutdown callback registration.
        kw_dynamic("_register_atexit", 1, usize::MAX, Type::None, &["func"]),
        // `threading._shutdown()`: interpreter-exit join of non-daemon
        // threads; called by `multiprocessing.process.BaseProcess._bootstrap`.
        f("_shutdown", 0, 0, Type::None),
    ],
    constants: &[
        // Empty base class; Hydro has no per-thread attribute storage.
        c("local", Type::Any),
        // `Barrier.wait` raises this when the barrier times out or is aborted.
        c("BrokenBarrierError", Type::Any),
        // `threading._dangling`: the live `Thread` objects CPython keeps in a
        // weak set for introspection. Hydro exposes a list holding the main
        // thread, which is what `list(threading._dangling)` iterates.
        c("_dangling", Type::List),
        // `threading._active`: `{ident: Thread}` for the live threads.
        c("_active", Type::Dict),
        // `threading.TIMEOUT_MAX`: the largest accepted blocking timeout.
        c("TIMEOUT_MAX", Type::Float),
        // `threading._PyRLock`/`._CRLock`: the pure-Python and C reentrant
        // lock classes. Hydro implements one native reentrant lock; both
        // names expose it so `test_threading` can exercise the lock protocol.
        c("_PyRLock", Type::Any),
        c("_CRLock", Type::Any),
    ],
};
