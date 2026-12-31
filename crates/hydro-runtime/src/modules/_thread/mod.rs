//! `_thread`: native OS threads, locks and the spawned-thread registry.

use super::ModuleDef;
use super::*;

/// Registry of spawned threads that have not been joined yet.
///
/// The lock is held only for map operations. `join` removes its handle and
/// releases the lock before blocking. Threads nobody joined are cleared out by
/// [`reap_finished`].
static THREADS: LazyLock<Mutex<Threads>> = LazyLock::new(|| {
    Mutex::new(Threads {
        spawned: HashMap::new(),
        reap_at: MIN_REAP,
    })
});

/// Table size below which finished threads are not looked for.
const MIN_REAP: usize = 16;

pub(crate) struct Threads {
    spawned: HashMap<i64, SpawnedThread>,
    /// Table size at which the next start looks for finished threads.
    reap_at: usize,
}

pub(crate) struct SpawnedThread {
    /// `None` once the thread ended and was reaped.
    handle: Option<JoinHandle<()>>,
    /// A non-daemon `threading.Thread`: the program waits for it at its end.
    /// `_thread.start_new_thread` threads end with the process.
    joined_at_exit: bool,
    /// The flag `Thread.is_alive` and `Thread.join` read.
    finished: Option<Arc<AtomicBool>>,
}

/// Locks the thread registry, ignoring poisoning (the map stays consistent
/// because no user code runs under the lock).
pub(crate) fn lock_registry() -> MutexGuard<'static, Threads> {
    THREADS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Drops the entries of threads that ended without being joined, which gives
/// their stacks back to the system. A `threading.Thread` keeps its own
/// finished flag; `_thread.join(id)` still needs the id, so such an entry only
/// loses its handle. Called once the table doubled, so a start stays cheap.
fn reap_finished(threads: &mut Threads) {
    if threads.spawned.len() < threads.reap_at {
        return;
    }
    threads.spawned.retain(|_, thread| {
        if thread.handle.as_ref().is_some_and(JoinHandle::is_finished) {
            thread.handle = None;
        }
        thread.handle.is_some() || thread.finished.is_none()
    });
    threads.reap_at = (threads.spawned.len() * 2).max(MIN_REAP);
}

/// Records that a spawned thread has left its closure.
///
/// A `Drop` guard (rather than a plain call at the end) keeps the live-thread
/// count, the Python-visible `finished` flag and the collector registration
/// correct even if the thread unwinds with a Rust panic;
/// `heap::leave_thread` marks the registration exited and wakes a waiting
/// collector.
struct ThreadExit {
    finished: Option<Arc<AtomicBool>>,
}

impl Drop for ThreadExit {
    fn drop(&mut self) {
        if let Some(finished) = &self.finished {
            finished.store(true, Ordering::Release);
        }
        heap::leave_thread();
    }
}

/// Discards the join handles inherited by a forked child. The threads they
/// referred to exist only in the parent, so the child must not join them.
///
/// After `fork` only the calling thread survives. Both resetting the registry
/// and dropping its handles are unsafe there: a registry mutex or allocator
/// state a vanished thread held at the fork stays held in the child, so
/// `try_lock` avoids the mutex and the old map is leaked instead of freed
/// (dropping `JoinHandle`s frees memory those threads allocated). Leaking the
/// inherited map is bounded and harmless — a child never joins parent threads
/// and can still run user code and exit, the common fork-test pattern.
pub(crate) fn after_fork_child() {
    if let Ok(mut registry) = THREADS.try_lock() {
        // The other threads ended with the fork: `join` returns at once.
        for thread in registry.spawned.values() {
            if let Some(finished) = &thread.finished {
                finished.store(true, Ordering::Release);
            }
        }
        std::mem::forget(std::mem::take(&mut registry.spawned));
    }
}

fn thread_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "start_new_thread" => start_new_thread(args[0], args[1]),
        "join" => join_thread(args[0]),
        "get_ident" => encode_int(heap::current_thread_id()),
        "allocate_lock" => value::lock_new(),
        // The reentrant lock is the same real object `threading.RLock` uses.
        "RLock" => value::lock_new_reentrant(),
        // `_count()`: the number of live threads.
        "_count" => encode_int(crate::heap::active_threads() as i64),
        // `interrupt_main(signum=SIGINT)`: deliver a signal through the
        // runtime's handler table (SIGINT by default), which raises
        // KeyboardInterrupt or invokes the installed handler like CPython's
        // main-thread interrupt.
        "interrupt_main" => {
            let signal = match args.first().copied() {
                None | Some(NONE) => 2,
                Some(item) => match value::as_integer(item) {
                    Some(number) => number,
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "'{}' object cannot be interpreted as an integer",
                                value::type_name(item)
                            ),
                        )
                    }
                },
            };
            crate::modules::signal_mod::call("raise_signal", &[encode_int(signal)])
        }
        // `stack_size([size])`: `threading.stack_size` forwards here.
        "stack_size" => thread_stack_size(args),
        _ => missing_attribute("_thread", function),
    }
}

/// Native stack of a Python thread: the usual `ulimit -s`, which CPython's
/// threads get, too. The static thread-local storage takes nearly 1 MiB of it
/// and `fiber::STACK_RESERVE` stays free, so a smaller one would fail ordinary
/// calls with `RecursionError`. Untouched pages cost no memory.
const NATIVE_STACK_SIZE: usize = 8 * 1024 * 1024;

/// Smallest stack size `_thread.stack_size` accepts: CPython's
/// `_PyOS_MIN_STACK_SIZE + SYSTEM_PAGE_SIZE` (32 KiB on the platforms Hydro
/// supports). `threading.stack_size` enforces the same minimum on the shared
/// setting.
const MIN_STACK_SIZE: i64 = 32768;

/// `_thread.stack_size([size])`: the stack size used for threads created
/// afterwards.
///
/// With no argument it returns the current setting (`0` = platform default).
/// With one it validates the value (`0` or at least 32 KiB), stores it and
/// returns the previous setting — the same state `threading.stack_size` reads
/// and writes, so the two spellings agree.
fn thread_stack_size(args: &[i64]) -> i64 {
    let current = THREAD_STACK_SIZE.load(Ordering::Acquire);
    let Some(&argument) = args.first() else {
        return encode_int(current);
    };
    let Some(number) = value::to_bigint(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        );
    };
    let Some(size) = number.to_i64() else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int");
    };
    if size < 0 {
        return exc::raise_with_message(VALUE_ERROR, "size must be positive");
    }
    if size != 0 && size < MIN_STACK_SIZE {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("size must be at least {MIN_STACK_SIZE} bytes"),
        );
    }
    THREAD_STACK_SIZE.store(size, Ordering::Release);
    encode_int(current)
}

/// `_thread.error`: the alias of `RuntimeError` CPython exposes.
fn thread_error() -> i64 {
    exc::exception_class(RUNTIME_ERROR)
}

/// Materialises a `_thread` constant that is a class value rather than a
/// literal.
fn thread_constant(name: &str) -> Option<i64> {
    match name {
        // CPython's `PY_TIMEOUT_MAX` expressed in seconds: the largest lock
        // timeout accepted before the nanosecond count overflows a 64-bit int.
        "TIMEOUT_MAX" => Some(value::float_new(9_223_372_036.854_775)),
        "error" => Some(thread_error()),
        _ => None,
    }
}

/// Validates the callable/arity pair shared by `_thread.start_new_thread` and
/// `threading.Thread`. Returns the `TypeError` message on mismatch.
fn spawn_arity_error(function: i64, argc: usize) -> Option<String> {
    let func = value::as_function(function)?;
    // `arity` is exact for generated wrappers. Native module functions store
    // their upper bound there, so consult the central spec for the lower
    // bound as well.
    match &func.body {
        value::FunctionBody::Wrapper { .. } | value::FunctionBody::Host { .. } => (func.arity
            != argc)
            .then(|| format!("function takes {} arguments ({argc} given)", func.arity)),
        // HNA functions store `min_args` in `arity`.
        value::FunctionBody::Hna { .. } => (func.arity != argc)
            .then(|| format!("function takes {} arguments ({argc} given)", func.arity)),
        value::FunctionBody::ContextFunction { .. } => None,
        // Getter and identity callables also have an exact arity; a partial
        // validates the combined argument list when it calls its target.
        value::FunctionBody::AttributeGetter { .. }
        | value::FunctionBody::ItemGetter { .. }
        | value::FunctionBody::MethodCaller { .. }
        | value::FunctionBody::Identity
        | value::FunctionBody::Exec { .. } => (func.arity != argc)
            .then(|| format!("function takes {} arguments ({argc} given)", func.arity)),
        value::FunctionBody::Partial { .. } | value::FunctionBody::BoundMethod { .. } => None,
        value::FunctionBody::Native { module, name } => {
            stdlib::function(module, name).and_then(|spec| {
                if argc >= spec.min_args && argc <= spec.max_args {
                    return None;
                }
                let detail = if spec.max_args == usize::MAX {
                    format!("at least {}", spec.min_args)
                } else if spec.min_args == spec.max_args {
                    format!("{} arguments", spec.max_args)
                } else {
                    format!("{} to {} arguments", spec.min_args, spec.max_args)
                };
                Some(format!("{module}.{name}() takes {detail} ({argc} given)"))
            })
        }
        // Builtins validate their own arity inside the call dispatcher.
        value::FunctionBody::Builtin(_) => None,
    }
}

/// Spawns an OS thread that calls `function` with `argv`.
///
/// Shared by `_thread.start_new_thread` and `threading.Thread.start`. The
/// heap is migrated to shared mode before the child exists, the child
/// registers itself (with the callable and arguments as explicit GC roots)
/// before running user code, and the returned id keys the join registry.
/// `finished` is set by the child just before it leaves the runtime, allowing
/// `Thread.is_alive` to observe termination. `daemon` is published for the
/// child's `current_thread()`, whose placeholder reports it.
pub(crate) fn spawn_thread(
    function: i64,
    argv: Vec<i64>,
    finished: Option<Arc<AtomicBool>>,
    daemon: bool,
    thread_object: Option<i64>,
) -> Result<i64, String> {
    // All objects created so far (including `function` and every argument)
    // move into the shared heap before a second thread can observe them.
    heap::enable_shared();

    let id = heap::new_thread_id();
    // Publish the real `threading.Thread` object before the child starts so
    // `threading.current_thread()` returns the same object whose attributes
    // and `_state` the parent configured (multiprocessing.Pool relies on it).
    let object = thread_object.map(|thread_object| {
        let Some(thread) = value::as_thread(thread_object) else {
            return thread_object;
        };
        thread.id.store(id, Ordering::Release);
        thread
            .attr("_owner")
            .filter(|&owner| value::as_thread(owner).is_none())
            .unwrap_or(thread_object)
    });
    crate::modules::threading::remember_thread(id, object, daemon);
    let joined_at_exit = thread_object.is_some() && !daemon;
    let argc = argv.len();
    // Stable argument buffer: the boxed slice lives in the closure until the
    // thread has finished. Its tagged contents are not on either thread's
    // native stack, so they are registered as explicit roots below.
    let argv: Box<[i64]> = argv.into_boxed_slice();
    // The callable and the argument values are only reachable from this Rust
    // closure until the generated wrapper receives them; neither thread's
    // native stack necessarily holds them. Register them as explicit roots of
    // the child together with its GC registration.
    let mut roots = Vec::with_capacity(argc + 1);
    roots.push(function);
    roots.extend_from_slice(&argv);
    // Count the thread before it starts so the sweep can see the upcoming
    // thread (the collector proper waits on the GC registration table).
    heap::enter_thread();
    let (registered_tx, registered_rx) = std::sync::mpsc::channel::<()>();
    // `threading.stack_size(size)` can only ask for more than the default.
    let requested_stack = THREAD_STACK_SIZE.load(Ordering::Acquire);
    let builder = std::thread::Builder::new()
        .name(format!("hydro-thread-{id}"))
        .stack_size(NATIVE_STACK_SIZE.max(usize::try_from(requested_stack).unwrap_or(0)));
    let finished_flag = finished.clone();
    let spawned = builder.spawn(move || {
        heap::register_thread(id, roots);
        // Wake the spawner: the child is now visible to the collector
        // with stack bounds and roots before it reaches its first
        // safepoint.
        let _ = registered_tx.send(());
        heap::safepoint();
        let _exit = ThreadExit { finished };
        // SAFETY: `argv` outlives the call and `argc` matches its length; the callee
        // reads `argc` values (NULL for zero arguments, which it never dereferences).
        let _ = crate::builtins::call(function, argc, argv.as_ptr());
        // An exception cannot cross the thread boundary: report it like
        // an uncaught exception, as CPython's `_thread` does.
        if exc::pending() {
            let _ = exc::uncaught();
        }
    });
    match spawned {
        Ok(handle) => {
            // Wait until the child registered itself (and thereby installed
            // its roots). Until then the collector cannot sweep the closure
            // arguments.
            let _ = registered_rx.recv();
            let mut threads = lock_registry();
            reap_finished(&mut threads);
            threads.spawned.insert(
                id,
                SpawnedThread {
                    handle: Some(handle),
                    joined_at_exit,
                    finished: finished_flag,
                },
            );
            Ok(id)
        }
        Err(_) => {
            // The child never ran, so only the pre-counted live thread is
            // rolled back; the spawner's own registration stays intact.
            heap::leave_unstarted_thread();
            crate::modules::threading::forget_thread(id);
            Err("can't start new thread".to_string())
        }
    }
}

/// `_thread.start_new_thread(fn, args)`.
///
/// Validates the callable and the argument sequence (arity is checked before
/// spawning so callers see a `TypeError` instead of a traceback on stderr),
/// then delegates to [`spawn_thread`]. Returns the thread id as a tagged
/// integer.
pub(crate) fn start_new_thread(function: i64, args_value: i64) -> i64 {
    if value::as_function(function).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "start_new_thread() argument 1 must be callable, not {}",
                value::type_name(function)
            ),
        );
    }
    let argv: Vec<i64> = if let Some(items) = value::as_list(args_value) {
        items.to_vec()
    } else if let Some(items) = value::as_tuple(args_value) {
        items.to_vec()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "start_new_thread() argument 2 must be a tuple, not {}",
                value::type_name(args_value)
            ),
        );
    };
    if let Some(message) = spawn_arity_error(function, argv.len()) {
        return exc::raise_with_message(TYPE_ERROR, &message);
    }
    match spawn_thread(function, argv, None, false, None) {
        Ok(id) => encode_int(id),
        Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
    }
}

/// Joins a spawned thread by id, parking for the collector while it blocks.
/// The handle is removed from the registry; a second join is an error.
pub(crate) fn join_spawned(id: i64) -> Result<(), String> {
    let thread = lock_registry().spawned.remove(&id);
    let Some(thread) = thread else {
        return Err("invalid thread id".to_string());
    };
    let Some(handle) = thread.handle else {
        return Ok(());
    };
    // The registry lock is released; park for the collector while the join
    // blocks, then wait for a running collection before returning to user
    // code.
    heap::blocking_enter();
    let result = handle.join();
    heap::blocking_leave();
    match result {
        Ok(()) => Ok(()),
        Err(_) => Err("thread terminated with an exception".to_string()),
    }
}

/// Waits until every non-daemon `threading.Thread` has ended, including those
/// started meanwhile. A signal handler that raises (Ctrl+C) ends the wait.
pub(crate) fn join_non_daemon() {
    let own = heap::current_thread_id();
    let mut pause = Duration::from_micros(50);
    loop {
        let running = lock_registry().spawned.iter().any(|(&id, thread)| {
            thread.joined_at_exit
                && id != own
                && thread
                    .handle
                    .as_ref()
                    .is_some_and(|handle| !handle.is_finished())
        });
        if !running {
            return;
        }
        heap::blocking_enter();
        std::thread::sleep(pause);
        heap::blocking_leave();
        pause = (pause * 2).min(Duration::from_millis(5));
        crate::modules::signal_mod::dispatch_pending();
        if exc::pending() {
            let error = exc::pending_value();
            exc::clear();
            exc::report_unraisable(error, NONE, "Exception ignored on threading shutdown");
            return;
        }
    }
}

/// `_thread.join(id)` — Hydro extension; CPython's `_thread` has no join.
///
/// Unknown and already-joined ids raise `RuntimeError`.
pub(crate) fn join_thread(handle_value: i64) -> i64 {
    let Some(id) = value::as_integer(handle_value) else {
        return exc::raise_with_message(RUNTIME_ERROR, "invalid thread id");
    };
    match join_spawned(id) {
        Ok(()) => NONE,
        Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
    }
}

// threading / queue / multiprocessing / pickle

/// Fallback for constructor slots the frontend omitted (`None` means default).
pub(crate) fn optional(args: &[i64], index: usize) -> i64 {
    args.get(index).copied().unwrap_or(NONE)
}

/// Validates a callable constructor argument.
pub(crate) fn callable_argument(context: &str, value_arg: i64) -> Result<i64, i64> {
    if value::as_function(value_arg).is_some() {
        Ok(value_arg)
    } else {
        Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{context} 'target' must be callable, not {}",
                value::type_name(value_arg)
            ),
        ))
    }
}

/// `args=None` becomes an empty argument list; tuples and lists are copied.
pub(crate) fn argument_sequence(context: &str, value_arg: i64) -> Result<Vec<i64>, i64> {
    if value_arg == NONE {
        return Ok(Vec::new());
    }
    if let Some(items) = value::as_list(value_arg) {
        return Ok(items.to_vec());
    }
    if let Some(items) = value::as_tuple(value_arg) {
        return Ok(items.to_vec());
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{context} 'args' must be a tuple or list, not {}",
            value::type_name(value_arg)
        ),
    ))
}

/// `name=None` selects the next default name (`Thread-N` / `Process-N`).
pub(crate) fn thread_name(
    context: &str,
    value_arg: i64,
    prefix: &str,
    next: &AtomicUsize,
) -> Result<String, i64> {
    if value_arg == NONE {
        return Ok(format!("{prefix}-{}", next.fetch_add(1, Ordering::Relaxed)));
    }
    match value::as_str(value_arg) {
        Some(name) => Ok(name.to_string()),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{context} 'name' must be a str, not {}",
                value::type_name(value_arg)
            ),
        )),
    }
}

/// `maxsize <= 0` (and `None`) mean unbounded.
pub(crate) fn maxsize_argument(value_arg: i64) -> Result<usize, i64> {
    if value_arg == NONE {
        return Ok(0);
    }
    let Some(maxsize) = value::as_integer(value_arg) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(value_arg)
            ),
        ));
    };
    if maxsize <= 0 {
        return Ok(0);
    }
    Ok(usize::try_from(maxsize).unwrap_or(usize::MAX))
}

pub(crate) fn default_thread_counter() -> &'static AtomicUsize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    &NEXT
}

pub(crate) fn default_process_counter() -> &'static AtomicUsize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    &NEXT
}

/// Base class used when a user subclasses `threading.Thread`.
/// The subclass keeps normal user-class storage while `start`/`join`/
/// `is_alive` delegate to a native Thread object stored on the instance.
pub(crate) fn threading_thread_base() -> i64 {
    let join = value::native_function_new("threading", "_threadbase_join", 2);
    value::function_set_params(join, vec!["self".to_string(), "timeout".to_string()]);
    let methods = vec![
        (
            "__init__".to_string(),
            value::native_function_new("threading", "_threadbase_init", 4),
        ),
        (
            "start".to_string(),
            value::native_function_new("threading", "_threadbase_start", 1),
        ),
        ("join".to_string(), join),
        (
            "is_alive".to_string(),
            value::native_function_new("threading", "_threadbase_is_alive", 1),
        ),
        (
            "run".to_string(),
            value::native_function_new("threading", "_threadbase_run", 1),
        ),
    ];
    value::class_new("Thread".to_string(), NONE, methods)
}

fn threadbase_native(instance: i64) -> Option<i64> {
    value::instance_attr(instance, "_hydro_thread")
}

pub(crate) fn threadbase_start(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.start() missing self");
    };
    if threadbase_native(instance).is_some() {
        return exc::raise_with_message(RUNTIME_ERROR, "threads can only be started once");
    }
    let run = crate::core::methods::getattr(instance, b"run".as_ptr(), 3);
    if exc::pending() {
        return NONE;
    }
    // A user subclass stores its own `daemon` attribute (`Thread.__init__`
    // accepts the keyword); the native thread inherits it.
    let daemon = value::instance_attr(instance, "daemon")
        .map(value::truthy)
        .unwrap_or(false);
    let thread = value::thread_new_with_daemon(run, Vec::new(), "Thread".to_string(), daemon);
    let result = crate::core::methods::call(thread, b"start".as_ptr(), 5, 0, std::ptr::null());
    if exc::pending() {
        return result;
    }
    value::instance_setattr(instance, "_hydro_thread".to_string(), thread);
    NONE
}

pub(crate) fn threadbase_join(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.join() missing self");
    };
    let Some(thread) = threadbase_native(instance) else {
        return NONE;
    };
    crate::core::methods::call(
        thread,
        b"join".as_ptr(),
        4,
        args.len().saturating_sub(1),
        args[1..].as_ptr(),
    )
}

pub(crate) fn threadbase_is_alive(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.is_alive() missing self");
    };
    let Some(thread) = threadbase_native(instance) else {
        return value::FALSE;
    };
    crate::core::methods::call(thread, b"is_alive".as_ptr(), 8, 0, std::ptr::null())
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(thread_call),
    constant: Some(thread_constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
