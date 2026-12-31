//! `threading`: threads, locks, barriers, semaphores and introspection.

use crate::core::wait_signal::WaitSignal;
use super::ModuleDef;
use super::*;

pub(crate) static THREAD_STACK_SIZE: AtomicI64 = AtomicI64::new(0);

/// Smallest stack size `threading.stack_size` accepts. `PTHREAD_STACK_MIN` is
/// lower on Linux, but CPython documents 32 KiB as the smallest value that
/// leaves room for the interpreter itself.
const MIN_THREAD_STACK_SIZE: i64 = 32768;

/// `threading.stack_size([size])`: read or set the stack size for new threads.
///
/// With no argument it returns the current setting (`0` = platform default).
/// With one it validates the value — `0` or at least 32 KiB, CPython's rule —
/// stores it, and returns the previous setting. [`spawn_thread`] passes the
/// value to `std::thread::Builder::stack_size`, so the setting really applies
/// to threads created afterwards.
fn threading_stack_size(args: &[i64]) -> i64 {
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
    if size < 0 || (size != 0 && size < MIN_THREAD_STACK_SIZE) {
        return exc::raise_with_message(VALUE_ERROR, "size must be positive");
    }
    THREAD_STACK_SIZE.store(size, Ordering::Release);
    encode_int(current)
}

/// CPython's internal pre-shutdown registration (used by `concurrent.futures`
/// to stop its workers before the program joins its threads).
fn threading_register_atexit(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    crate::modules::atexit::Stack::Threading.register(args, keywords);
    NONE
}

fn threading_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "stack_size" => threading_stack_size(args),
        // `Thread(...)` is the cached class value (see `thread_class`), so a
        // module call constructs through the class and runs the native
        // `__init__`. The reduced slot layout (`target`, `args`, `name`,
        // `daemon`, `kwargs`, `context`) is decoded there.
        "Thread" => crate::builtins::call(thread_class(), args.len(), args.as_ptr()),
        "_thread_init" => thread_init(args),
        "_thread_run" => thread_run(args),
        "_thread_start" => thread_start(args),
        "_thread_join" => thread_join(args),
        "_thread_is_alive" => thread_is_alive(args),
        "_thread_get_name" => thread_get_name(args),
        "_thread_set_name" => thread_set_name(args),
        "_thread_get_daemon" => thread_get_daemon(args),
        "_thread_set_daemon" => thread_set_daemon(args),
        "_thread_get_ident" => thread_get_ident(args),
        "_thread_get_native_id" => thread_get_native_id(args),
        "Timer" => crate::builtins::call(timer_class(), args.len(), args.as_ptr()),
        "_timer_init" => timer_init(args),
        "_timer_run" => timer_run(args),
        "_timer_cancel" => timer_cancel(args),
        "Lock" => value::lock_new(),
        "RLock" => value::lock_new_reentrant(),
        "_PyRLock" => value::lock_new_reentrant(),
        "_CRLock" => value::lock_new_reentrant(),
        "Event" => value::event_new(),
        // `Condition` is a class value (see `condition_class`) so a module
        // call constructs through the class and runs the native `__init__`.
        "Condition" => crate::builtins::call(condition_class(), args.len(), args.as_ptr()),
        "_condition_init" => condition_init(args),
        "_condition_acquire" => condition_acquire(args),
        "_condition_release" => condition_release(args),
        "_condition_enter" => condition_enter(args),
        "_condition_exit" => condition_exit(args),
        "_condition_wait" => condition_wait(args),
        "_condition_wait_for" => condition_wait_for(args),
        "_condition_notify" => condition_notify(args, false),
        "_condition_notify_all" => condition_notify(args, true),
        "_condition_is_owned" => condition_is_owned_method(args),
        "_condition_repr" => condition_repr(args),
        // `Semaphore`/`BoundedSemaphore` are class values (see
        // `semaphore_class`), so a module call constructs through the class
        // and runs the native `__init__`.
        "Semaphore" => crate::builtins::call(semaphore_class(false), args.len(), args.as_ptr()),
        "BoundedSemaphore" => {
            crate::builtins::call(semaphore_class(true), args.len(), args.as_ptr())
        }
        "_semaphore_init" => semaphore_init(args, false),
        "_semaphore_bounded_init" => semaphore_init(args, true),
        "_semaphore_acquire" => semaphore_acquire(args),
        "_semaphore_release" => semaphore_release(args),
        "_semaphore_enter" => semaphore_enter(args),
        "_semaphore_exit" => semaphore_exit(args),
        "_semaphore_value" => semaphore_value(args),
        "_semaphore_initial" => semaphore_initial(args),
        "_semaphore_repr" => semaphore_repr(args),
        "_thread_noop" => NONE,
        "_register_atexit" => threading_register_atexit(args, &[]),
        "_shutdown" => {
            crate::modules::atexit::shutdown_threads();
            NONE
        }
        "excepthook" | "__excepthook__" => threading_excepthook(args),
        // The trace/profile hooks are importable but inert: the runtime has
        // no per-line trace callback machinery. CPython stores them and
        // returns `None`.
        "settrace" | "setprofile" => NONE,
        // `Barrier` is a class value (see `barrier_class`), so a module call
        // constructs through the class and runs the native `__init__`.
        "Barrier" => crate::builtins::call(barrier_class(), args.len(), args.as_ptr()),
        "_barrier_init" => barrier_init(args),
        "_barrier_wait" => barrier_wait(args),
        "_barrier_reset" => barrier_reset(args),
        "_barrier_abort" => barrier_abort(args),
        "_barrier_parties" => barrier_parties(args),
        "_barrier_n_waiting" => barrier_n_waiting(args),
        "_barrier_broken" => barrier_broken(args),
        "get_ident" => encode_int(heap::current_thread_id()),
        "current_thread" => threading_current_thread(),
        "main_thread" => threading_thread_for_ident(1),
        "active_count" => encode_int(heap::active_threads() as i64),
        "enumerate" => threading_enumerate(),
        "_threadbase_init" => NONE,
        "_threadbase_run" => NONE,
        "_threadbase_start" => crate::modules::_thread::threadbase_start(args),
        "_threadbase_join" => crate::modules::_thread::threadbase_join(args),
        "_threadbase_is_alive" => crate::modules::_thread::threadbase_is_alive(args),
        _ => missing_attribute("threading", function),
    }
}

/// What `current_thread()` knows about a live thread.
struct LiveThread {
    /// The `threading.Thread` object, once one is known.
    object: Option<i64>,
    daemon: bool,
}

/// The live threads by ident. An entry appears when the thread is spawned (or
/// first asks for its object) and goes when it leaves the runtime. The
/// collector reads the table, so nothing may allocate while it is locked.
static LIVE_THREADS: LazyLock<Mutex<HashMap<i64, LiveThread>>> = LazyLock::new(Mutex::default);

fn lock_live_threads() -> MutexGuard<'static, HashMap<i64, LiveThread>> {
    LIVE_THREADS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Returns (creating on first use) the `Thread` object of `ident`.
///
/// A thread started through `threading.Thread` has the object it was started
/// with. Others get a placeholder, named `MainThread` for the main thread
/// (id 1) and `Thread-<id>` otherwise, which is kept while the thread lives so
/// that repeated `current_thread()` calls return the same object.
fn threading_thread_for_ident(ident: i64) -> i64 {
    let (known, daemon) = match lock_live_threads().get(&ident) {
        Some(thread) => (thread.object, thread.daemon),
        None => (None, false),
    };
    if let Some(object) = known {
        return object;
    }
    let name = if ident == 1 {
        "MainThread".to_string()
    } else {
        format!("Thread-{ident}")
    };
    let object = value::thread_new_with_daemon(NONE, Vec::new(), name, daemon);
    if let Some(state) = value::as_thread(object) {
        state.id.store(ident, Ordering::Release);
    }
    let mut threads = lock_live_threads();
    if ident == 1 || ident == heap::current_thread_id() {
        threads.entry(ident).or_insert(LiveThread {
            object: None,
            daemon,
        });
    }
    match threads.get_mut(&ident) {
        Some(thread) => *thread.object.get_or_insert(object),
        None => object,
    }
}

/// Announces a thread that is about to start.
pub(crate) fn remember_thread(ident: i64, object: Option<i64>, daemon: bool) {
    lock_live_threads().insert(ident, LiveThread { object, daemon });
}

/// Drops what is known about a thread that has ended or could not start.
pub(crate) fn forget_thread(ident: i64) {
    lock_live_threads().remove(&ident);
}

/// Forgets every thread (a fresh program run).
pub(crate) fn forget_all_threads() {
    lock_live_threads().clear();
}

/// Calls `visit` with the `Thread` object of every live thread.
pub(crate) fn for_each_thread_object(mut visit: impl FnMut(i64)) {
    for object in lock_live_threads().values().filter_map(|t| t.object) {
        visit(object);
    }
}

/// `Thread.daemon` inherited by a thread created with an omitted `daemon`
/// argument: CPython's `Thread.__init__` copies `current_thread().daemon`.
fn current_thread_daemon() -> bool {
    let ident = heap::current_thread_id();
    lock_live_threads()
        .get(&ident)
        .is_some_and(|thread| thread.daemon)
}

/// `threading.current_thread()`: the `Thread` object for the running thread.
fn threading_current_thread() -> i64 {
    threading_thread_for_ident(heap::current_thread_id())
}

/// `threading.enumerate()`: the live `Thread` objects, main thread first.
///
/// `test.support.threading_helper` and the official `test_threading`/
/// `test_os` suite list running threads this way, so the result must be a real
/// list of the same identity-stable objects `current_thread()` returns. The
/// registry already drops a worker before it exits, so no dead thread leaks
/// into the snapshot.
/// The live thread ids used by `enumerate()`/`_active`.
///
/// The registry is authoritative once the runtime has installed its main
/// registration; a fresh unit-test process may not have done so yet, and the
/// calling thread is always an observable live thread.
fn live_thread_ids() -> Vec<i64> {
    let mut ids = heap::thread_ids();
    let current = heap::current_thread_id();
    if !ids.contains(&current) {
        ids.push(current);
        ids.sort_unstable();
    }
    ids
}

fn threading_enumerate() -> i64 {
    let ids = live_thread_ids();
    let roots = heap::root_values(&[]);
    let mut threads = Vec::with_capacity(ids.len());
    for id in ids {
        let thread = threading_thread_for_ident(id);
        heap::push_scoped_root(thread);
        threads.push(thread);
    }
    let list = value::list_new(threads);
    heap::release_roots(roots);
    list
}

/// `threading._active`: the `{ident: Thread}` snapshot of live threads.
///
/// CPython updates this mapping as threads start and exit; Hydro derives it
/// from the live thread registry on each read, so an exited worker disappears
/// and every value is the same identity-stable `Thread` object
/// `current_thread()` returns.
fn threading_active() -> i64 {
    let ids = live_thread_ids();
    let roots = heap::root_values(&[]);
    let mut pairs = Vec::with_capacity(ids.len());
    for id in ids {
        let thread = threading_thread_for_ident(id);
        heap::push_scoped_root(thread);
        pairs.push((encode_int(id), thread));
    }
    let dict = value::dict_new(pairs);
    heap::release_roots(roots);
    dict
}

// threading.Thread

/// Serialises the start/attribute transition of a `threading.Thread`
/// instance, so two racing `start()` calls cannot both spawn.
static THREAD_START_LOCK: Mutex<()> = Mutex::new(());

/// A native method body of the `threading.Thread` class.
fn thread_native(name: &'static str, arity: usize) -> i64 {
    value::native_function_new("threading", name, arity)
}

/// Reads an instance attribute with `None` as the default.
fn thread_instance_attr(instance: i64, name: &str) -> i64 {
    value::instance_attr(instance, name).unwrap_or(NONE)
}

/// The native thread object stored on a started instance, if any.
fn thread_native_object(instance: i64) -> Option<i64> {
    let native = value::instance_attr(instance, "_native")?;
    value::as_thread(native).map(|_| native)
}

/// `Thread.__init__(target=None, args=(), name=None, daemon=None,
/// kwargs=None, context=None)`.
///
/// Stores the activity and identity on the instance; `start` spawns the real
/// native thread and `run` invokes the target with these arguments.
fn thread_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.__init__() missing self");
    };
    let target = match crate::modules::_thread::optional(args, 1) {
        NONE => NONE,
        target => match crate::modules::_thread::callable_argument("Thread()", target) {
            Ok(target) => target,
            Err(err) => return err,
        },
    };
    let raw_args = crate::modules::_thread::optional(args, 2);
    let argv = match crate::modules::_thread::argument_sequence("Thread()", raw_args) {
        Ok(argv) => argv,
        Err(err) => return err,
    };
    let name = match crate::modules::_thread::thread_name(
        "Thread()",
        crate::modules::_thread::optional(args, 3),
        "Thread",
        crate::modules::_thread::default_thread_counter(),
    ) {
        Ok(name) => name,
        Err(err) => return err,
    };
    // `daemon=None` inherits `current_thread().daemon`; any other value is
    // stored as a bool, exactly like CPython's `Thread.__init__`.
    let daemon = match crate::modules::_thread::optional(args, 4) {
        NONE => current_thread_daemon(),
        flag => value::truthy(flag),
    };
    let kwargs = match crate::modules::_thread::optional(args, 5) {
        NONE => NONE,
        dict if value::as_dict(dict).is_some() => dict,
        other => {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "Thread() argument 'kwargs' must be a dict, not {}",
                    value::type_name(other)
                ),
            )
        }
    };
    let context = crate::modules::_thread::optional(args, 6);
    // Store the owned inputs first: the instance then keeps them rooted while
    // the remaining attributes are allocated.
    let args_value = if raw_args == NONE {
        value::tuple_new(argv)
    } else {
        raw_args
    };
    let roots =
        heap::root_values(&[instance, target, raw_args, args_value, kwargs, context]);
    let name_value = value::str_alloc(name);
    let name_roots = heap::root_values(std::slice::from_ref(&name_value));
    value::instance_setattr(instance, "_target".to_string(), target);
    value::instance_setattr(instance, "_args".to_string(), args_value);
    value::instance_setattr(instance, "_kwargs".to_string(), kwargs);
    value::instance_setattr(instance, "_name".to_string(), name_value);
    value::instance_setattr(instance, "_daemon".to_string(), value::bool_value(daemon));
    value::instance_setattr(instance, "_context".to_string(), context);
    value::instance_setattr(instance, "_started".to_string(), value::FALSE);
    value::instance_setattr(instance, "_native".to_string(), NONE);
    heap::release_roots(name_roots);
    heap::release_roots(roots);
    NONE
}

/// `Thread.run()`: call the stored target with `args` and `kwargs`.
///
/// A subclass overriding `run` replaces this body entirely; `start` stores
/// the bound `self.run` on the native thread, so the override is honoured.
fn thread_run(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.run() missing self");
    };
    let target = thread_instance_attr(instance, "_target");
    if target == NONE {
        return NONE;
    }
    let raw_args = thread_instance_attr(instance, "_args");
    let argv = match crate::modules::_thread::argument_sequence("Thread.run()", raw_args) {
        Ok(argv) => argv,
        Err(err) => return err,
    };
    let kwargs = thread_instance_attr(instance, "_kwargs");
    // The instance keeps the target/arguments rooted; root the callable and
    // the flattened positional values while the partial takes its copy.
    let mut roots_source = Vec::with_capacity(argv.len() + 3);
    roots_source.push(instance);
    roots_source.push(target);
    roots_source.push(kwargs);
    roots_source.extend_from_slice(&argv);
    let roots = heap::root_values(&roots_source);
    let callable = if kwargs == NONE {
        target
    } else {
        let pairs = match value::as_dict(kwargs) {
            Some(pairs) => pairs,
            None => {
                heap::release_roots(roots);
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "Thread.run() argument 'kwargs' must be a dict, not {}",
                        value::type_name(kwargs)
                    ),
                );
            }
        };
        let mut keywords = Vec::with_capacity(pairs.len());
        for &(key, item) in pairs {
            let Some(keyword) = value::as_str(key) else {
                heap::release_roots(roots);
                return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
            };
            keywords.push((keyword.to_string(), item));
        }
        value::partial_new_with_keywords(target, Vec::new(), keywords)
    };
    let callable_roots = heap::root_values(std::slice::from_ref(&callable));
    let _ = crate::builtins::call(callable, argv.len(), argv.as_ptr());
    heap::release_roots(callable_roots);
    heap::release_roots(roots);
    // CPython's `run` never exposes the target's return value.
    NONE
}

/// `Thread.start()`: spawn the real OS thread that runs `self.run`.
fn thread_start(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.start() missing self");
    };
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("Thread.start() takes 1 positional argument ({} given)", args.len()),
        );
    }
    {
        let _guard = THREAD_START_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if value::truthy(thread_instance_attr(instance, "_started")) {
            return exc::raise_with_message(RUNTIME_ERROR, "threads can only be started once");
        }
        // Mark the instance started before spawning (CPython's started event
        // is set by the child); a failed spawn rolls the flag back.
        value::instance_setattr(instance, "_started".to_string(), value::TRUE);
    }
    // Resolve `self.run` through the normal attribute protocol so a subclass
    // override (including one installed later on the instance) runs.
    let run = crate::core::methods::getattr(instance, b"run".as_ptr(), 3);
    if exc::pending() {
        value::instance_setattr(instance, "_started".to_string(), value::FALSE);
        return NONE;
    }
    let name = value::as_str(thread_instance_attr(instance, "_name"))
        .unwrap_or("Thread")
        .to_string();
    let daemon = value::truthy(thread_instance_attr(instance, "_daemon"));
    let context = thread_instance_attr(instance, "_context");
    let roots = heap::root_values(&[instance, run]);
    // An explicit `contextvars.Context` runs the whole body inside it;
    // otherwise the child starts with the fresh empty context CPython creates
    // when `sys.flags.thread_inherit_context` is false.
    let target = if context == NONE {
        run
    } else {
        crate::modules::contextvars::bind_thread_context(context, run)
    };
    if exc::pending() {
        value::instance_setattr(instance, "_started".to_string(), value::FALSE);
        heap::release_roots(roots);
        return NONE;
    }
    let target_roots = heap::root_values(std::slice::from_ref(&target));
    let thread = value::thread_new_with_daemon(target, Vec::new(), name, daemon);
    heap::release_roots(target_roots);
    let thread_roots = heap::root_values(std::slice::from_ref(&thread));
    if let Some(native) = value::as_thread(thread) {
        // The worker's `current_thread()` resolves the Python-level Thread
        // instance rather than this internal native object, so attributes
        // assigned before `start()` (Pool's `_state`) stay visible.
        native.set_attr("_owner".to_string(), instance);
    }
    value::instance_setattr(instance, "_native".to_string(), thread);
    let result = crate::core::methods::call(thread, b"start".as_ptr(), 5, 0, std::ptr::null());
    if exc::pending() {
        value::instance_setattr(instance, "_started".to_string(), value::FALSE);
    }
    heap::release_roots(thread_roots);
    heap::release_roots(roots);
    result
}

/// `Thread.join(timeout=None)`: wait for the native thread to finish.
fn thread_join(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.join() missing self");
    };
    let Some(native) = thread_native_object(instance) else {
        return exc::raise_with_message(
            RUNTIME_ERROR,
            "cannot join thread before it is started",
        );
    };
    // Joining the current thread would deadlock; CPython rejects it.
    let id = value::as_thread(native).map(|thread| thread.id.load(Ordering::Acquire));
    if id == Some(heap::current_thread_id()) {
        return exc::raise_with_message(RUNTIME_ERROR, "cannot join current thread");
    }
    // `join(None)` is the same as `join()`: the native dispatcher only treats
    // an absent argument as "wait forever".
    let timeout = args.get(1).copied().unwrap_or(NONE);
    if timeout == NONE {
        return crate::core::methods::call(native, b"join".as_ptr(), 4, 0, std::ptr::null());
    }
    crate::core::methods::call(native, b"join".as_ptr(), 4, 1, &timeout as *const i64)
}

/// `Thread.is_alive()`: whether the native thread is between start and finish.
fn thread_is_alive(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.is_alive() missing self");
    };
    let Some(native) = thread_native_object(instance) else {
        return value::FALSE;
    };
    crate::core::methods::call(native, b"is_alive".as_ptr(), 8, 0, std::ptr::null())
}

/// `Thread.ident`: the Java-style thread id, or `None` before start.
fn thread_get_ident(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.ident missing self");
    };
    let Some(native) = thread_native_object(instance) else {
        return NONE;
    };
    match value::as_thread(native).map(|thread| thread.id.load(Ordering::Acquire)) {
        Some(id) if id != 0 => ops::int_result(id),
        _ => NONE,
    }
}

/// `Thread.native_id`: Hydro threads expose the same runtime id as `ident`.
fn thread_get_native_id(args: &[i64]) -> i64 {
    thread_get_ident(args)
}

/// `Thread.name` getter.
fn thread_get_name(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.name missing self");
    };
    let name = value::as_str(thread_instance_attr(instance, "_name"))
        .unwrap_or("Thread")
        .to_string();
    value::str_alloc(name)
}

/// `Thread.name` setter and the deprecated `setName` alias.
fn thread_set_name(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.name missing self");
    };
    let Some(&name) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.name requires a value");
    };
    let name = match value::as_str(name) {
        Some(name) => name.to_string(),
        None => value::to_string(name),
    };
    value::instance_setattr(instance, "_name".to_string(), value::str_alloc(name));
    NONE
}

/// `Thread.daemon` getter and the deprecated `isDaemon` alias.
fn thread_get_daemon(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.daemon missing self");
    };
    value::bool_value(value::truthy(thread_instance_attr(instance, "_daemon")))
}

/// `Thread.daemon` setter and the deprecated `setDaemon` alias.
fn thread_set_daemon(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.daemon missing self");
    };
    let Some(&flag) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "Thread.daemon requires a value");
    };
    if value::truthy(thread_instance_attr(instance, "_started")) {
        return exc::raise_with_message(RUNTIME_ERROR, "cannot set daemon status of active thread");
    }
    value::instance_setattr(
        instance,
        "_daemon".to_string(),
        value::bool_value(value::truthy(flag)),
    );
    NONE
}

/// The cached `threading.Thread` class.
///
/// Its methods are native bodies dispatched by this module, so `type(t)`,
/// `hasattr(threading.Thread, "start")`, `isinstance` and subclassing all see
/// the real class surface while the concurrency still runs on the runtime's
/// `_thread` spawning machinery.
fn thread_class() -> i64 {
    const KEY: &str = "threading.Thread.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let init = thread_native("_thread_init", 7);
    let run = thread_native("_thread_run", 1);
    let start = thread_native("_thread_start", 1);
    let join = thread_native("_thread_join", 2);
    value::function_set_params(join, vec!["self".to_string(), "timeout".to_string()]);
    let is_alive = thread_native("_thread_is_alive", 1);
    let get_name = thread_native("_thread_get_name", 1);
    let set_name = thread_native("_thread_set_name", 2);
    let get_daemon = thread_native("_thread_get_daemon", 1);
    let set_daemon = thread_native("_thread_set_daemon", 2);
    let get_ident = thread_native("_thread_get_ident", 1);
    let get_native_id = thread_native("_thread_get_native_id", 1);
    let functions = [
        init,
        run,
        start,
        join,
        is_alive,
        get_name,
        set_name,
        get_daemon,
        set_daemon,
        get_ident,
        get_native_id,
    ];
    let function_roots = heap::root_values(&functions);
    let methods = vec![
        ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
        ("run".to_string(), run, hydro_ir::MethodKind::Normal),
        ("start".to_string(), start, hydro_ir::MethodKind::Normal),
        ("join".to_string(), join, hydro_ir::MethodKind::Normal),
        (
            "is_alive".to_string(),
            is_alive,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "setDaemon".to_string(),
            set_daemon,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "isDaemon".to_string(),
            get_daemon,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "setName".to_string(),
            set_name,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "getName".to_string(),
            get_name,
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let attrs = vec![
        (
            "name".to_string(),
            value::property_new(get_name, set_name, NONE),
        ),
        (
            "daemon".to_string(),
            value::property_new(get_daemon, set_daemon, NONE),
        ),
        (
            "ident".to_string(),
            value::property_new(get_ident, NONE, NONE),
        ),
        (
            "native_id".to_string(),
            value::property_new(get_native_id, NONE, NONE),
        ),
    ];
    let descriptors: Vec<i64> = attrs.iter().map(|(_, descriptor)| *descriptor).collect();
    let descriptor_roots = heap::root_values(&descriptors);
    let class = value::class_new_full("Thread".to_string(), NONE, methods, attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(descriptor_roots);
    heap::release_roots(function_roots);
    class
}

// threading.Timer

/// `threading.Timer(interval, function, args=None, kwargs=None)`: a Thread
/// whose `run` waits for the interval, then calls `function(*args, **kwargs)`
/// unless `cancel()` set the finished event. The class derives from the
/// Python-level Thread base so `start`/`join`/`is_alive` reuse the
/// `_threadbase_*` machinery; only the constructor, body and cancel hook are
/// Timer-specific.
fn timer_class() -> i64 {
    const KEY: &str = "threading.Timer.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let base = crate::modules::_thread::threading_thread_base();
    let init = value::native_function_new("threading", "_timer_init", 5);
    let run = value::native_function_new("threading", "_timer_run", 1);
    let cancel = value::native_function_new("threading", "_timer_cancel", 1);
    let roots = heap::root_values(&[base, init, run, cancel]);
    let methods = vec![
        ("__init__".to_string(), init),
        ("run".to_string(), run),
        ("cancel".to_string(), cancel),
    ];
    let class = value::class_new("Timer".to_string(), base, methods);
    if class != NONE {
        let class_roots = heap::root_values(std::slice::from_ref(&class));
        globals::registry_set(KEY, class);
        heap::release_roots(class_roots);
    }
    heap::release_roots(roots);
    class
}

/// Converts a Timer interval to seconds; a non-number is rejected now, before
/// a worker thread ever starts.
fn timer_seconds(value: i64) -> Option<f64> {
    let seconds = value::as_float(value).or_else(|| {
        value::as_integer(value).map(|integer| integer as f64)
    })?;
    // `Duration::from_secs_f64` panics on NaN/negative input; a Timer with a
    // non-finite or negative interval fires immediately in CPython because its
    // Event wait times out at once.
    Some(if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    })
}

/// `Timer.__init__(self, interval, function, args=None, kwargs=None)`.
fn timer_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Timer.__init__() missing self");
    };
    let interval = args.get(1).copied().unwrap_or(NONE);
    let function = args.get(2).copied().unwrap_or(NONE);
    let Some(seconds) = timer_seconds(interval) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Timer interval must be a real number, not {}",
                value::type_name(interval)
            ),
        );
    };
    let call_args = args.get(3).copied().unwrap_or(NONE);
    let call_kwargs = args.get(4).copied().unwrap_or(NONE);
    let finished = value::event_new();
    let interval_value = value::float_new(seconds);
    let roots = heap::root_values(&[
        finished,
        interval_value,
        function,
        call_args,
        call_kwargs,
    ]);
    value::instance_setattr(instance, "interval".to_string(), interval_value);
    value::instance_setattr(instance, "function".to_string(), function);
    value::instance_setattr(instance, "args".to_string(), call_args);
    value::instance_setattr(instance, "kwargs".to_string(), call_kwargs);
    value::instance_setattr(instance, "finished".to_string(), finished);
    heap::release_roots(roots);
    NONE
}

/// `Timer.run(self)`: wait for the interval, then call the target unless it
/// was cancelled. Runs on the worker thread created by `Thread.start`.
fn timer_run(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return NONE;
    };
    let seconds = value::instance_attr(instance, "interval")
        .and_then(timer_seconds)
        .unwrap_or(0.0);
    let Some(finished) = value::instance_attr(instance, "finished") else {
        return NONE;
    };
    let cancelled = value::as_event(finished)
        .is_some_and(|event| event.wait(Some(Duration::from_secs_f64(seconds))));
    if cancelled {
        return NONE;
    }
    let function = value::instance_attr(instance, "function").unwrap_or(NONE);
    if function == NONE {
        return NONE;
    }
    let call_args = match value::instance_attr(instance, "args").unwrap_or(NONE) {
        NONE => Vec::new(),
        argument => match value::as_list(argument).or_else(|| value::as_tuple(argument)) {
            Some(items) => items.to_vec(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "Timer args must be a sequence, not {}",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    let kwargs = match value::instance_attr(instance, "kwargs").unwrap_or(NONE) {
        NONE => Vec::new(),
        argument => match value::as_dict(argument) {
            Some(pairs) => pairs.to_vec(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "Timer kwargs must be a mapping, not {}",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    let mut roots_source = Vec::with_capacity(1 + call_args.len() + kwargs.len());
    roots_source.push(function);
    roots_source.extend_from_slice(&call_args);
    roots_source.extend(kwargs.iter().map(|(_, item)| *item));
    let roots = heap::root_values(&roots_source);
    let mut pairs: Vec<i64> = Vec::with_capacity(kwargs.len() * 2);
    for (name, item) in &kwargs {
        let Some(name) = value::as_str(*name) else {
            heap::release_roots(roots);
            return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
        };
        pairs.push(value::str_alloc(name.to_string()));
        pairs.push(*item);
    }
    let _ = crate::core::builtins::call_kw(
        function,
        call_args.len(),
        call_args.as_ptr(),
        kwargs.len(),
        pairs.as_ptr(),
    );
    heap::release_roots(roots);
    NONE
}

/// `Timer.cancel(self)`: wake the worker and suppress the target call.
fn timer_cancel(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return NONE;
    };
    if let Some(event) = value::instance_attr(instance, "finished").and_then(value::as_event) {
        event.set();
    }
    NONE
}

// threading.Barrier

/// Mutable part of a barrier, protected by its mutex.
///
/// `state` mirrors CPython's `Barrier._state`: `0` filling, `1` draining,
/// `-1` resetting and `-2` broken. Hydro adds `2` for "the release action is
/// running": CPython holds the condition lock across the action, which a
/// callback could not use to inspect the barrier, so the action runs outside
/// the mutex while every waiter stays parked. `count` is the number of threads
/// that have entered the current generation.
struct BarrierInner {
    state: i8,
    count: usize,
}

/// Shared state of a `threading.Barrier`.
///
/// The state lives for as long as any thread can reach the barrier: methods
/// clone the `Arc` out of the table before blocking, so a concurrent `reset`
/// or `abort` never invalidates a waiter's state. Like `EventState`, the
/// condition variable is independent of the heap, and waiters park for the
/// collector through `blocking_enter`/`blocking_leave`.
struct BarrierState {
    parties: usize,
    timeout: Option<Duration>,
    inner: Mutex<BarrierInner>,
    changed: WaitSignal,
}

impl BarrierState {
    fn new(parties: usize, timeout: Option<Duration>) -> BarrierState {
        BarrierState {
            parties,
            timeout,
            inner: Mutex::new(BarrierInner { state: 0, count: 0 }),
            changed: WaitSignal::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BarrierInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// CPython's `_exit`: the last leaver of a draining/resetting generation
    /// returns the barrier to the filling state and wakes threads waiting in
    /// `_enter`.
    fn exit(&self, inner: &mut BarrierInner) {
        if inner.count == 0 && (inner.state == -1 || inner.state == 1) {
            inner.state = 0;
            self.changed.notify_all();
        }
    }
}

/// Identifier source for entries of [`barrier_table`]. Identifiers are never
/// reused, so a table lookup can never observe the state of a dead barrier.
fn barrier_ids() -> &'static AtomicU64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    &NEXT
}

/// Rust-side state of every live barrier, keyed by the id stored on the
/// instance. Only plain data is held here (no Hydro values), so the map never
/// needs collector tracing.
///
/// The collector has no finalizer hook for native state, so an entry outlives
/// its Python instance; each is a few dozen bytes, and re-initialising an
/// instance replaces its entry instead of adding another.
fn barrier_table() -> &'static Mutex<HashMap<u64, Arc<BarrierState>>> {
    static TABLE: LazyLock<Mutex<HashMap<u64, Arc<BarrierState>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &TABLE
}

/// Registers a fresh barrier state and returns its tagged id.
fn barrier_register(state: BarrierState) -> i64 {
    let id = barrier_ids().fetch_add(1, Ordering::Relaxed);
    barrier_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(id, Arc::new(state));
    encode_int(id as i64)
}

/// Looks up the state of `instance` from the id `__init__` stored on it.
fn barrier_state(instance: i64) -> Option<Arc<BarrierState>> {
    let id = value::as_integer(value::instance_attr(instance, "_hydro_barrier_id")?)?;
    let id = u64::try_from(id).ok()?;
    barrier_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&id)
        .cloned()
}

/// Converts a Python timeout argument. `None` means "wait forever"; negative
/// values are clamped to zero (CPython's `Condition.wait` treats them as an
/// immediate expiration), and finite values are clamped so `Instant +
/// Duration` cannot overflow.
fn barrier_timeout(arg: i64) -> Result<Option<Duration>, i64> {
    if arg == NONE {
        return Ok(None);
    }
    let seconds =
        value::as_float(arg).or_else(|| value::as_integer(arg).map(|number| number as f64));
    let Some(seconds) = seconds else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "timeout must be a float or int, not {}",
                value::type_name(arg)
            ),
        ));
    };
    let seconds = if seconds.is_nan() {
        0.0
    } else {
        seconds.clamp(0.0, 10.0 * 365.0 * 86_400.0)
    };
    Ok(Some(Duration::from_secs_f64(seconds)))
}

/// The cached `threading.BrokenBarrierError` class.
///
/// It derives from the native `RuntimeError` class, so the frontend's
/// `RuntimeError` approximation of user-class handlers matches, while
/// `except threading.BrokenBarrierError` and `type()` observe the real class.
fn broken_barrier_class() -> i64 {
    const KEY: &str = "threading.BrokenBarrierError.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    // `exc::exception_class` keeps the base class rooted in its own cache.
    let class = value::class_new(
        "BrokenBarrierError".to_string(),
        exc::exception_class(RUNTIME_ERROR),
        Vec::new(),
    );
    let roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(roots);
    class
}

/// Raises `threading.BrokenBarrierError`, preserving the Python class on the
/// exception payload.
fn raise_broken_barrier() -> i64 {
    let instance = crate::builtins::call(broken_barrier_class(), 0, std::ptr::null());
    if exc::pending() {
        return instance;
    }
    exc::raise_value(instance)
}

fn barrier_native(name: &'static str, arity: usize) -> i64 {
    value::native_function_new("threading", name, arity)
}

/// The cached `threading.Barrier` class.
///
/// The class carries the native methods plus the `parties`/`n_waiting`/
/// `broken` properties, so `type(b)`, `isinstance(b, threading.Barrier)` and
/// attribute reads behave like CPython. Construction runs the native
/// `__init__`, which registers the barrier state.
fn barrier_class() -> i64 {
    const KEY: &str = "threading.Barrier.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "__init__".to_string(),
            barrier_native("_barrier_init", 4),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "wait".to_string(),
            barrier_native("_barrier_wait", 2),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "reset".to_string(),
            barrier_native("_barrier_reset", 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "abort".to_string(),
            barrier_native("_barrier_abort", 1),
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let parties_getter = barrier_native("_barrier_parties", 1);
    let waiting_getter = barrier_native("_barrier_n_waiting", 1);
    let broken_getter = barrier_native("_barrier_broken", 1);
    // Every value created here lives on the Rust stack until the class is
    // built, which the collector does not scan; root them across the
    // allocations below.
    let mut roots = Vec::with_capacity(methods.len() + 6);
    roots.extend(methods.iter().map(|(_, function, _)| *function));
    roots.extend_from_slice(&[parties_getter, waiting_getter, broken_getter]);
    let function_roots = heap::root_values(&roots);
    let attrs = vec![
        (
            "parties".to_string(),
            value::property_new(parties_getter, NONE, NONE),
        ),
        (
            "n_waiting".to_string(),
            value::property_new(waiting_getter, NONE, NONE),
        ),
        (
            "broken".to_string(),
            value::property_new(broken_getter, NONE, NONE),
        ),
    ];
    let descriptors: Vec<i64> = attrs.iter().map(|(_, descriptor)| *descriptor).collect();
    let descriptor_roots = heap::root_values(&descriptors);
    let class = value::class_new_full("Barrier".to_string(), NONE, methods, attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(descriptor_roots);
    heap::release_roots(function_roots);
    class
}

/// `Barrier.__init__(parties, action=None, timeout=None)`.
fn barrier_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Barrier.__init__() missing self");
    };
    let parties = match args.get(1).copied().and_then(value::as_integer) {
        Some(parties) if parties >= 1 => usize::try_from(parties).unwrap_or(usize::MAX),
        Some(_) => {
            return exc::raise_with_message(VALUE_ERROR, "parties must be >= 1");
        }
        None => {
            return exc::raise_with_message(TYPE_ERROR, "Barrier() argument 1 must be an integer");
        }
    };
    let action = crate::modules::_thread::optional(args, 2);
    let timeout_arg = crate::modules::_thread::optional(args, 3);
    let timeout = match barrier_timeout(timeout_arg) {
        Ok(timeout) => timeout,
        Err(err) => return err,
    };
    // Re-initialising an existing barrier discards its old state.
    if let Some(old) = value::instance_attr(instance, "_hydro_barrier_id")
        .and_then(value::as_integer)
        .and_then(|old| u64::try_from(old).ok())
    {
        barrier_table()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&old);
    }
    let id = barrier_register(BarrierState::new(parties, timeout));
    value::instance_setattr(instance, "_hydro_barrier_id".to_string(), id);
    value::instance_setattr(instance, "_action".to_string(), action);
    NONE
}

/// `Barrier.wait(timeout=None)`: blocks until `parties` threads arrive or the
/// wait expires, returning this thread's arrival index (`0..parties-1`).
fn barrier_wait(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Barrier.wait() missing self");
    };
    let Some(state) = barrier_state(instance) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "Barrier is not initialised: call Barrier(parties) first",
        );
    };
    let timeout = match args.get(1).copied() {
        None | Some(NONE) => state.timeout,
        Some(arg) => match barrier_timeout(arg) {
            Ok(timeout) => timeout,
            Err(err) => return err,
        },
    };
    // The state mutex/condition are outside the heap, and the thread parks for
    // the collector while it may block. That bracket must not allocate, so the
    // release action and the exception construction run after it ends.
    heap::blocking_enter();
    let step = barrier_wait_step(&state, timeout);
    heap::blocking_leave();
    match step {
        BarrierStep::Released(index) => encode_int(index),
        BarrierStep::Broken => raise_broken_barrier(),
        BarrierStep::Trip(index) => {
            let failure = barrier_run_action(instance);
            heap::blocking_enter();
            barrier_finish_release(&state, failure.is_some());
            heap::blocking_leave();
            match failure {
                Some(result) => result,
                None => encode_int(index),
            }
        }
    }
}

/// Outcome of one non-allocating step of `Barrier.wait`.
enum BarrierStep {
    /// The generation released this thread; the value is its arrival index.
    Released(i64),
    /// The barrier is broken (or broke while this thread waited).
    Broken,
    /// This thread is the last arrival and must run the release action.
    Trip(i64),
}

/// Waits for the generation while parked for the collector.
///
/// Every outcome is allocation-free: the caller leaves the parking bracket
/// before running the action or raising `BrokenBarrierError`.
fn barrier_wait_step(state: &BarrierState, timeout: Option<Duration>) -> BarrierStep {
    let parties = state.parties;
    let mut inner = state.lock();
    // CPython's `_enter`: an in-flight generation drains (or resets) before a
    // new arrival may join it. State `2` is Hydro's private "action running"
    // marker (CPython instead holds the condition lock while it runs).
    while inner.state == -1 || inner.state == 1 || inner.state == 2 {
        inner = state
            .changed
            .wait(inner)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    if inner.state < 0 {
        drop(inner);
        return BarrierStep::Broken;
    }
    let index = inner.count;
    inner.count += 1;
    if index + 1 == parties {
        // `_release`: the last arrival trips the generation. The action runs
        // outside the barrier mutex (so a callback that inspects the barrier
        // cannot deadlock) in the "action running" state, which keeps every
        // waiter asleep until it finishes; an action that raises breaks the
        // generation, exactly like CPython.
        inner.state = 2;
        drop(inner);
        return BarrierStep::Trip(index as i64);
    }
    // `_wait`: sleep until the generation drains, breaks, or the timeout
    // expires.
    let mut timed_out = false;
    match timeout {
        None => {
            while inner.state == 0 || inner.state == 2 {
                inner = state
                    .changed
                    .wait(inner)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }
        Some(timeout) => {
            // CPython applies the timeout to the wait phase, after `_enter`.
            let deadline = Instant::now() + timeout;
            while inner.state == 0 || inner.state == 2 {
                // A release action that is still running is about to wake
                // this waiter; CPython cannot time out while it holds the
                // condition lock, so wait for it without the deadline.
                if inner.state == 2 {
                    inner = state
                        .changed
                        .wait(inner)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                }
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    break;
                }
                let (next, _) = state
                    .changed
                    .wait_timeout(inner, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner = next;
            }
        }
    }
    if timed_out {
        // A waiter that gives up breaks the generation, exactly like CPython.
        inner.state = -2;
        inner.count = inner.count.saturating_sub(1);
        state.changed.notify_all();
        state.exit(&mut inner);
        drop(inner);
        return BarrierStep::Broken;
    }
    inner.count = inner.count.saturating_sub(1);
    let broken = inner.state < 0;
    state.exit(&mut inner);
    drop(inner);
    if broken {
        BarrierStep::Broken
    } else {
        BarrierStep::Released(index as i64)
    }
}

/// Runs the barrier's release action, returning the pending exception on
/// failure.
fn barrier_run_action(instance: i64) -> Option<i64> {
    let action = value::instance_attr(instance, "_action").unwrap_or(NONE);
    if action == NONE || !value::truthy(action) {
        return None;
    }
    // The attribute read above is the only reference held on the Rust stack;
    // root it across the call so a collection cannot drop it.
    let action_roots = heap::root_values(&[action]);
    let result = crate::builtins::call(action, 0, std::ptr::null());
    heap::release_roots(action_roots);
    if exc::pending() {
        Some(result)
    } else {
        None
    }
}

/// Completes the trip of a generation after its action ran: drains (or
/// breaks) the generation and decrements the releaser's arrival count.
fn barrier_finish_release(state: &BarrierState, failed: bool) {
    let mut inner = state.lock();
    inner.count = inner.count.saturating_sub(1);
    if inner.state == 2 {
        // A concurrent `abort` may already have broken the generation; keep
        // its verdict.
        inner.state = if failed { -2 } else { 1 };
    }
    state.changed.notify_all();
    state.exit(&mut inner);
}

/// `Barrier.reset()`: return the barrier to its initial state, breaking any
/// threads currently waiting on it.
fn barrier_reset(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Barrier.reset() missing self");
    };
    let Some(state) = barrier_state(instance) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "Barrier is not initialised: call Barrier(parties) first",
        );
    };
    let mut inner = state.lock();
    if inner.count > 0 {
        if inner.state == 0 || inner.state == -2 {
            inner.state = -1;
        }
    } else {
        inner.state = 0;
    }
    state.changed.notify_all();
    NONE
}

/// `Barrier.abort()`: put the barrier into the broken state.
fn barrier_abort(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Barrier.abort() missing self");
    };
    let Some(state) = barrier_state(instance) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "Barrier is not initialised: call Barrier(parties) first",
        );
    };
    let mut inner = state.lock();
    inner.state = -2;
    state.changed.notify_all();
    NONE
}

/// `Barrier.parties` property.
fn barrier_parties(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Barrier.parties missing self");
    };
    match barrier_state(instance) {
        Some(state) => encode_int(state.parties as i64),
        None => exc::raise_with_message(ATTRIBUTE_ERROR, "Barrier has no state"),
    }
}

/// `Barrier.n_waiting` property.
fn barrier_n_waiting(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Barrier.n_waiting missing self");
    };
    match barrier_state(instance) {
        Some(state) => {
            let waiting = {
                let inner = state.lock();
                if inner.state == 0 || inner.state == 2 {
                    inner.count
                } else {
                    0
                }
            };
            encode_int(waiting as i64)
        }
        None => exc::raise_with_message(ATTRIBUTE_ERROR, "Barrier has no state"),
    }
}

/// `Barrier.broken` property.
fn barrier_broken(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Barrier.broken missing self");
    };
    match barrier_state(instance) {
        Some(state) => {
            let broken = { state.lock().state == -2 };
            value::bool_value(broken)
        }
        None => exc::raise_with_message(ATTRIBUTE_ERROR, "Barrier has no state"),
    }
}

// threading.Semaphore

/// Counter and wakeup condition of a `threading.Semaphore`.
///
/// The value lives in Rust memory (not on the heap) and is shared by every
/// thread that holds the instance; the condition variable parks waiters for
/// the collector through `heap::blocking_enter`/`blocking_leave`. `initial`
/// is `Some` only for `BoundedSemaphore`, whose `release` may not take the
/// counter above that value.
struct SemaphoreState {
    value: Mutex<i64>,
    changed: WaitSignal,
    initial: Option<i64>,
}

impl SemaphoreState {
    fn lock(&self) -> MutexGuard<'_, i64> {
        self.value
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn current(&self) -> i64 {
        *self.lock()
    }
}

/// Identifier source for entries of [`semaphore_table`].
fn semaphore_ids() -> &'static AtomicU64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    &NEXT
}

/// Rust-side state of every live semaphore, keyed by the id stored on the
/// instance. Only plain data is held here, so the map never needs collector
/// tracing.
fn semaphore_table() -> &'static Mutex<HashMap<u64, Arc<SemaphoreState>>> {
    static TABLE: LazyLock<Mutex<HashMap<u64, Arc<SemaphoreState>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &TABLE
}

fn semaphore_register(state: SemaphoreState) -> i64 {
    let id = semaphore_ids().fetch_add(1, Ordering::Relaxed);
    semaphore_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(id, Arc::new(state));
    encode_int(id as i64)
}

/// Looks up the state of `instance` from the id `__init__` stored on it.
fn semaphore_state(instance: i64) -> Option<Arc<SemaphoreState>> {
    let id = value::as_integer(value::instance_attr(instance, "_hydro_semaphore_id")?)?;
    let id = u64::try_from(id).ok()?;
    semaphore_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&id)
        .cloned()
}

fn semaphore_native(name: &'static str, arity: usize) -> i64 {
    value::native_function_new("threading", name, arity)
}

/// The cached `threading.Semaphore`/`BoundedSemaphore` class.
///
/// The class carries the native methods, the `_value` property and (for the
/// bounded flavour) `_initial_value`, so `type(sem)`, `isinstance` and
/// attribute reads behave like CPython. Construction runs the native
/// `__init__`, which registers the shared counter.
fn semaphore_class(bounded: bool) -> i64 {
    let key = if bounded {
        "threading.BoundedSemaphore.class"
    } else {
        "threading.Semaphore.class"
    };
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let init_name = if bounded {
        "_semaphore_bounded_init"
    } else {
        "_semaphore_init"
    };
    let methods = vec![
        (
            "__init__".to_string(),
            semaphore_native(init_name, 2),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "acquire".to_string(),
            semaphore_native("_semaphore_acquire", 3),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "release".to_string(),
            semaphore_native("_semaphore_release", 2),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__enter__".to_string(),
            semaphore_native("_semaphore_enter", 1),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__exit__".to_string(),
            semaphore_native("_semaphore_exit", 4),
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__repr__".to_string(),
            semaphore_native("_semaphore_repr", 1),
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let value_getter = semaphore_native("_semaphore_value", 1);
    let initial_getter = semaphore_native("_semaphore_initial", 1);
    let mut roots: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    roots.push(value_getter);
    roots.push(initial_getter);
    let function_roots = heap::root_values(&roots);
    let mut attrs = vec![(
        "_value".to_string(),
        value::property_new(value_getter, NONE, NONE),
    )];
    if bounded {
        attrs.push((
            "_initial_value".to_string(),
            value::property_new(initial_getter, NONE, NONE),
        ));
    }
    let descriptors: Vec<i64> = attrs.iter().map(|(_, descriptor)| *descriptor).collect();
    let descriptor_roots = heap::root_values(&descriptors);
    let name = if bounded {
        "BoundedSemaphore"
    } else {
        "Semaphore"
    };
    let class = value::class_new_full(name.to_string(), NONE, methods, attrs);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(key, class);
    heap::release_roots(class_roots);
    heap::release_roots(descriptor_roots);
    heap::release_roots(function_roots);
    class
}

/// `Semaphore.__init__(value=1)` / `BoundedSemaphore.__init__(value=1)`.
fn semaphore_init(args: &[i64], bounded: bool) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Semaphore.__init__() missing self");
    };
    let value = match args.get(1).copied() {
        None | Some(NONE) => 1,
        Some(argument) => match value::as_integer(argument) {
            Some(value) => value,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    if value < 0 {
        return exc::raise_with_message(VALUE_ERROR, "semaphore initial value must be >= 0");
    }
    // Re-initialising an existing semaphore discards its old state.
    if let Some(old) = value::instance_attr(instance, "_hydro_semaphore_id")
        .and_then(value::as_integer)
        .and_then(|old| u64::try_from(old).ok())
    {
        semaphore_table()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&old);
    }
    let id = semaphore_register(SemaphoreState {
        value: Mutex::new(value),
        changed: WaitSignal::new(),
        initial: if bounded { Some(value) } else { None },
    });
    value::instance_setattr(instance, "_hydro_semaphore_id".to_string(), id);
    NONE
}

/// Numeric timeout argument, clamped like `Condition.wait` (negative and NaN
/// mean "already expired"; the upper clamp keeps `Instant` arithmetic safe).
fn semaphore_timeout(arg: i64) -> Result<Duration, i64> {
    let seconds = value::as_float(arg).or_else(|| value::as_integer(arg).map(|n| n as f64));
    let Some(seconds) = seconds else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "timeout must be a float or int, not {}",
                value::type_name(arg)
            ),
        ));
    };
    let seconds = if seconds.is_nan() {
        0.0
    } else {
        seconds.clamp(0.0, 10.0 * 365.0 * 86_400.0)
    };
    Ok(Duration::from_secs_f64(seconds))
}

/// Non-allocating wait step, run between `blocking_enter`/`blocking_leave`.
fn semaphore_acquire_step(
    state: &SemaphoreState,
    blocking: bool,
    timeout: Option<Duration>,
) -> bool {
    let mut value = state.lock();
    if *value > 0 {
        *value -= 1;
        return true;
    }
    if !blocking {
        return false;
    }
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    loop {
        match deadline {
            None => {
                value = state
                    .changed
                    .wait(value)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (guard, _) = state
                    .changed
                    .wait_timeout(value, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                value = guard;
            }
        }
        if *value > 0 {
            *value -= 1;
            return true;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }
    }
}

/// `Semaphore.acquire(blocking=True, timeout=None)`.
fn semaphore_acquire(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Semaphore.acquire() missing self");
    };
    let Some(state) = semaphore_state(instance) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "Semaphore is not initialised: construct it through threading.Semaphore()",
        );
    };
    // Keyword binding pads omitted slots with `None`, which is also the
    // default for both parameters.
    let blocking = match args.get(1).copied() {
        None | Some(NONE) => true,
        Some(argument) => value::truthy(argument),
    };
    let timeout = match args.get(2).copied() {
        None | Some(NONE) => None,
        Some(argument) => match semaphore_timeout(argument) {
            Ok(timeout) => Some(timeout),
            Err(err) => return err,
        },
    };
    if !blocking && timeout.is_some() {
        return exc::raise_with_message(
            VALUE_ERROR,
            "can't specify timeout for non-blocking acquire",
        );
    }
    // Only a call that has to wait parks for the collector.
    if semaphore_acquire_step(&state, false, None) {
        return value::TRUE;
    }
    if !blocking || timeout.is_some_and(|timeout| timeout.is_zero()) {
        return value::FALSE;
    }
    heap::blocking_enter();
    let acquired = semaphore_acquire_step(&state, blocking, timeout);
    heap::blocking_leave();
    value::bool_value(acquired)
}

/// `Semaphore.release(n=1)`.
fn semaphore_release(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Semaphore.release() missing self");
    };
    let n = match args.get(1).copied() {
        None | Some(NONE) => 1,
        Some(argument) => match value::as_integer(argument) {
            Some(n) => n,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    if n < 1 {
        return exc::raise_with_message(VALUE_ERROR, "n must be one or more");
    }
    let Some(state) = semaphore_state(instance) else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "Semaphore has no state");
    };
    let mut value = state.lock();
    if let Some(initial) = state.initial {
        match value.checked_add(n) {
            Some(updated) if updated <= initial => *value = updated,
            _ => {
                drop(value);
                return exc::raise_with_message(VALUE_ERROR, "Semaphore released too many times");
            }
        }
    } else {
        match value.checked_add(n) {
            Some(updated) => *value = updated,
            None => {
                drop(value);
                return exc::raise_with_message(OVERFLOW_ERROR, "semaphore value overflow");
            }
        }
    }
    state.changed.notify_all();
    NONE
}

/// `Semaphore.__enter__`: the blocking acquire, returning `True`.
fn semaphore_enter(args: &[i64]) -> i64 {
    match args.first() {
        Some(instance) => semaphore_acquire(&[*instance]),
        None => exc::raise_with_message(TYPE_ERROR, "Semaphore.__enter__() missing self"),
    }
}

/// `Semaphore.__exit__`: releases once; the exception (if any) propagates.
fn semaphore_exit(args: &[i64]) -> i64 {
    match args.first() {
        Some(instance) => semaphore_release(&[*instance]),
        None => exc::raise_with_message(TYPE_ERROR, "Semaphore.__exit__() missing self"),
    }
}

/// `Semaphore._value` property.
fn semaphore_value(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Semaphore._value missing self");
    };
    match semaphore_state(instance) {
        Some(state) => ops::int_result(state.current()),
        None => exc::raise_with_message(ATTRIBUTE_ERROR, "Semaphore has no state"),
    }
}

/// `BoundedSemaphore._initial_value` property.
fn semaphore_initial(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Semaphore._initial_value missing self");
    };
    match semaphore_state(instance) {
        Some(state) => ops::int_result(state.initial.unwrap_or(0)),
        None => exc::raise_with_message(ATTRIBUTE_ERROR, "Semaphore has no state"),
    }
}

/// `Semaphore.__repr__`: `<threading.Semaphore at 0x...: value=N>` (and
/// `value=N/initial` for the bounded flavour).
fn semaphore_repr(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Semaphore.__repr__ missing self");
    };
    let Some(state) = semaphore_state(instance) else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "Semaphore has no state");
    };
    let current = state.current();
    let address = (instance & !value::TAG_MASK) as usize;
    let text = match state.initial {
        Some(initial) => {
            format!("<threading.BoundedSemaphore at {address:#x}: value={current}/{initial}>")
        }
        None => format!("<threading.Semaphore at {address:#x}: value={current}>"),
    };
    value::str_alloc(text)
}

// threading.Condition
//
// A native class that follows CPython's algorithm: the condition owns (or is
// handed) a real lock, and every waiter parks on a private lock that
// `notify` releases. The state lives in two instance attributes, `_lock` and
// `_waiters` (a list of the waiters' locks), which the collector traces like
// any other attribute.

const CONDITION_LOCK: &str = "_lock";
const CONDITION_WAITERS: &str = "_waiters";

fn condition_native(name: &'static str, arity: usize) -> i64 {
    let function = value::native_function_new("threading", name, arity);
    match name {
        "_condition_release" => fixed_entry(function, &["self"], condition_release_entry),
        "_condition_enter" => fixed_entry(function, &["self"], condition_enter_entry),
        "_condition_exit" => fixed_entry(function, EXIT_PARAMETERS, condition_exit_entry),
        _ => {}
    }
    function
}

const EXIT_PARAMETERS: &[&str] = &["self", "exc_type", "exc", "tb"];

/// Gives a native method exactly `parameters` and an entry of its own, so a
/// call site reaches it without the module dispatcher.
fn fixed_entry(function: i64, parameters: &[&str], entry: extern "C" fn(*const i64) -> i64) {
    let signature = parameters
        .iter()
        .map(|name| value::ParamMeta {
            name: name.to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: None,
        })
        .collect();
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry as *const () as usize);
}

extern "C" fn condition_release_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    condition_release(&[unsafe { *argv }])
}

extern "C" fn condition_enter_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `[self]`.
    condition_enter(&[unsafe { *argv }])
}

extern "C" fn condition_exit_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder passes one value per name in `EXIT_PARAMETERS`.
    condition_exit(unsafe { std::slice::from_raw_parts(argv, EXIT_PARAMETERS.len()) })
}

/// The cached `threading.Condition` class.
fn condition_class() -> i64 {
    const KEY: &str = "threading.Condition.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let table: [(&str, &'static str, usize); 11] = [
        ("__init__", "_condition_init", 2),
        ("acquire", "_condition_acquire", 3),
        ("release", "_condition_release", 1),
        ("__enter__", "_condition_enter", 1),
        ("__exit__", "_condition_exit", 4),
        ("wait", "_condition_wait", 2),
        ("wait_for", "_condition_wait_for", 3),
        ("notify", "_condition_notify", 2),
        ("notify_all", "_condition_notify_all", 1),
        ("_is_owned", "_condition_is_owned", 1),
        ("__repr__", "_condition_repr", 1),
    ];
    let methods: Vec<(String, i64, hydro_ir::MethodKind)> = table
        .iter()
        .map(|(name, native, arity)| {
            (
                name.to_string(),
                condition_native(native, *arity),
                hydro_ir::MethodKind::Normal,
            )
        })
        .collect();
    let roots: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let function_roots = heap::root_values(&roots);
    let class = value::class_new_full("Condition".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(function_roots);
    class
}

/// Calls `lock.<name>(*args)` on any lock-like object.
fn condition_lock_call(lock: i64, name: &str, args: &[i64]) -> i64 {
    if value::as_lock(lock).is_some() {
        let plan = crate::core::methods::native_lock_plan(name.as_bytes());
        if let Some((handler, min, max)) = plan {
            if (usize::from(min)..=usize::from(max)).contains(&args.len()) {
                if let Some(result) = handler(lock, args) {
                    return result;
                }
            }
        }
    }
    crate::core::methods::call(lock, name.as_ptr(), name.len(), args.len(), args.as_ptr())
}

/// The `(lock, waiters)` pair of a constructed condition.
fn condition_parts(args: &[i64], method: &str) -> Result<(i64, i64, i64), i64> {
    let Some(&instance) = args.first() else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("Condition.{method}() missing self"),
        ));
    };
    match (
        value::instance_attr(instance, CONDITION_LOCK),
        value::instance_attr(instance, CONDITION_WAITERS),
    ) {
        (Some(lock), Some(waiters)) => Ok((instance, lock, waiters)),
        _ => Err(exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "Condition is not initialised: construct it through threading.Condition()",
        )),
    }
}

/// `Condition._is_owned` for a native or foreign lock.
fn condition_owned(lock: i64) -> bool {
    if let Some(native) = value::as_lock(lock) {
        return if native.is_reentrant() {
            native.recursion_count() > 0
        } else {
            // CPython's fallback: a plain lock another thread cannot be told
            // apart from, so "locked" counts as owned.
            native.locked()
        };
    }
    let answer = condition_lock_call(lock, "_is_owned", &[]);
    if exc::pending() {
        exc::clear();
        let got = condition_lock_call(lock, "acquire", &[value::FALSE]);
        if exc::pending() {
            exc::clear();
            return false;
        }
        if value::truthy(got) {
            condition_lock_call(lock, "release", &[]);
            if exc::pending() {
                exc::clear();
            }
            return false;
        }
        return true;
    }
    value::truthy(answer)
}

fn condition_init(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "Condition.__init__() missing self");
    };
    let lock = match args.get(1).copied() {
        None | Some(NONE) => value::lock_new_reentrant(),
        Some(lock) => lock,
    };
    let roots = heap::root_values(&[instance, lock]);
    let waiters = value::list_new(Vec::new());
    value::instance_setattr(instance, CONDITION_LOCK.to_string(), lock);
    value::instance_setattr(instance, CONDITION_WAITERS.to_string(), waiters);
    heap::release_roots(roots);
    NONE
}

/// `Condition.acquire(*args)`: forwards to the underlying lock.
fn condition_acquire(args: &[i64]) -> i64 {
    let (_, lock, _) = match condition_parts(args, "acquire") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    let rest: Vec<i64> = args[1..].to_vec();
    condition_lock_call(lock, "acquire", &rest)
}

fn condition_release(args: &[i64]) -> i64 {
    let (_, lock, _) = match condition_parts(args, "release") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    condition_lock_call(lock, "release", &[])
}

fn condition_enter(args: &[i64]) -> i64 {
    let (_, lock, _) = match condition_parts(args, "__enter__") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    condition_lock_call(lock, "__enter__", &[])
}

fn condition_exit(args: &[i64]) -> i64 {
    let (_, lock, _) = match condition_parts(args, "__exit__") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    condition_lock_call(lock, "__exit__", &args[1..])
}

fn condition_is_owned_method(args: &[i64]) -> i64 {
    let (_, lock, _) = match condition_parts(args, "_is_owned") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    value::bool_value(condition_owned(lock))
}

/// The wait itself. Returns whether a `notify` woke the waiter (`false` on a
/// timeout) or the raised exception.
fn condition_wait_for_notify(
    lock: i64,
    waiters: i64,
    timeout: Option<f64>,
) -> Result<bool, i64> {
    if !condition_owned(lock) {
        return Err(exc::raise_with_message(
            RUNTIME_ERROR,
            "cannot wait on un-acquired lock",
        ));
    }
    let waiter = value::lock_new();
    let roots = heap::root_values(&[waiter, lock, waiters]);
    let Some(waiter_lock) = value::as_lock(waiter) else {
        heap::release_roots(roots);
        return Err(exc::raise_with_message(
            RUNTIME_ERROR,
            "cannot create the waiter lock",
        ));
    };
    waiter_lock.acquire(true);
    if let Some(mut items) = value::list_items_mut(waiters) {
        items.push(waiter);
    }
    // `RLock._release_save`: drop every recursion level, restore them after.
    let depth = value::as_lock(lock)
        .filter(|native| native.is_reentrant())
        .map_or(1, |native| native.recursion_count().max(1));
    for _ in 0..depth {
        condition_lock_call(lock, "release", &[]);
        if exc::pending() {
            heap::release_roots(roots);
            return Err(NONE);
        }
    }
    let notified = match timeout {
        None => waiter_lock.acquire_timed(true, None),
        Some(seconds) if seconds > 0.0 => waiter_lock.acquire_timed(true, Some(seconds)),
        Some(_) => waiter_lock.acquire_timed(false, None),
    };
    // `_acquire_restore`: take the lock back before anything else runs.
    for _ in 0..depth {
        condition_lock_call(lock, "acquire", &[]);
    }
    if !notified {
        if let Some(mut items) = value::list_items_mut(waiters) {
            items.retain(|&candidate| candidate != waiter);
        }
    }
    heap::release_roots(roots);
    if exc::pending() {
        return Err(NONE);
    }
    Ok(notified)
}

fn condition_timeout(arg: Option<i64>) -> Result<Option<f64>, i64> {
    match arg {
        None | Some(NONE) => Ok(None),
        Some(argument) => semaphore_timeout(argument).map(|d| Some(d.as_secs_f64())),
    }
}

/// `Condition.wait(timeout=None)`.
fn condition_wait(args: &[i64]) -> i64 {
    let (_, lock, waiters) = match condition_parts(args, "wait") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    let timeout = match condition_timeout(args.get(1).copied()) {
        Ok(timeout) => timeout,
        Err(err) => return err,
    };
    match condition_wait_for_notify(lock, waiters, timeout) {
        Ok(notified) => value::bool_value(notified),
        Err(err) => err,
    }
}

/// `Condition.wait_for(predicate, timeout=None)`.
fn condition_wait_for(args: &[i64]) -> i64 {
    let (_, lock, waiters) = match condition_parts(args, "wait_for") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    let Some(&predicate) = args.get(1) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "Condition.wait_for() missing required argument: 'predicate'",
        );
    };
    let mut waittime = match condition_timeout(args.get(2).copied()) {
        Ok(timeout) => timeout,
        Err(err) => return err,
    };
    let mut endtime: Option<Instant> = None;
    let mut result = crate::builtins::call(predicate, 0, std::ptr::null());
    if exc::pending() {
        return NONE;
    }
    while !value::truthy(result) {
        if let Some(seconds) = waittime {
            match endtime {
                None => {
                    endtime = Some(Instant::now() + Duration::from_secs_f64(seconds.max(0.0)));
                }
                Some(end) => {
                    let now = Instant::now();
                    if now >= end {
                        break;
                    }
                    waittime = Some((end - now).as_secs_f64());
                }
            }
        }
        if let Err(err) = condition_wait_for_notify(lock, waiters, waittime) {
            return err;
        }
        result = crate::builtins::call(predicate, 0, std::ptr::null());
        if exc::pending() {
            return NONE;
        }
    }
    result
}

/// `Condition.notify(n=1)` / `Condition.notify_all()`.
fn condition_notify(args: &[i64], all: bool) -> i64 {
    let (_, lock, waiters) = match condition_parts(args, "notify") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    let count = if all {
        i64::MAX
    } else {
        match args.get(1).copied() {
            None | Some(NONE) => 1,
            Some(argument) => match value::as_integer(argument) {
                Some(count) => count,
                None => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "'{}' object cannot be interpreted as an integer",
                            value::type_name(argument)
                        ),
                    )
                }
            },
        }
    };
    if !condition_owned(lock) {
        return exc::raise_with_message(RUNTIME_ERROR, "cannot notify on un-acquired lock");
    }
    let woken: Vec<i64> = match value::list_items_mut(waiters) {
        Some(mut items) => {
            let take = usize::try_from(count.max(0)).unwrap_or(usize::MAX).min(items.len());
            items.drain(..take).collect()
        }
        None => Vec::new(),
    };
    let roots = heap::root_values(&woken);
    for waiter in woken {
        if let Some(waiter_lock) = value::as_lock(waiter) {
            // An already released waiter (its wait timed out) is skipped.
            waiter_lock.release();
        }
    }
    heap::release_roots(roots);
    NONE
}

fn condition_repr(args: &[i64]) -> i64 {
    let (_, lock, waiters) = match condition_parts(args, "__repr__") {
        Ok(parts) => parts,
        Err(err) => return err,
    };
    let lock_text = value::repr(lock);
    if exc::pending() {
        exc::clear();
    }
    let count = value::list_items_mut(waiters).map_or(0, |items| items.len());
    value::str_alloc(format!("<Condition({lock_text}, {count})>"))
}

// threading.excepthook / threading._dangling

/// `threading.excepthook(args)`: the default worker-exception reporter.
///
/// `args` is an `ExceptHookArgs` sequence (or the equivalent namespace). Only
/// the first three fields — `exc_type`, `exc_value`, `exc_traceback` — reach
/// the shared exception printer; `thread` selects the "Exception in thread"
/// heading in CPython and is not re-rendered here.
fn threading_excepthook(args: &[i64]) -> i64 {
    let Some(&hook_args) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "excepthook() missing required argument 'args' (pos 1)",
        );
    };
    let mut fields = [NONE; 3];
    if let Some(items) = value::as_tuple(hook_args).or_else(|| value::as_list(hook_args)) {
        for (slot, item) in fields.iter_mut().zip(items.iter()) {
            *slot = *item;
        }
    } else if let Some(pairs) = value::as_namespace(hook_args) {
        for (name, item) in pairs {
            match name.as_str() {
                "exc_type" => fields[0] = *item,
                "exc_value" => fields[1] = *item,
                "exc_traceback" => fields[2] = *item,
                _ => {}
            }
        }
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "excepthook() argument must be ExceptHookArgs, not {}",
                value::type_name(hook_args)
            ),
        );
    }
    if fields[0] == NONE && fields[1] == NONE {
        return NONE;
    }
    exc::excepthook(fields[0], fields[1], fields[2])
}

/// `threading._dangling`: a list holding the main thread, the object
/// introspection code iterates. CPython uses a weak set; Hydro has no weak
/// references, so the list is identity-stable and grows no further.
fn threading_dangling() -> i64 {
    const KEY: &str = "threading._dangling";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let main = threading_thread_for_ident(1);
    let roots = heap::root_values(&[main]);
    let list = value::list_new(vec![main]);
    globals::registry_set(KEY, list);
    heap::release_roots(roots);
    list
}

/// Keyword-capable adapter for `threading`: named parameters are bound by the
/// generic binder, so any leftover keyword matches no signature.
fn threading_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function == "_register_atexit" {
        return threading_register_atexit(args, keywords);
    }
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    threading_call(function, args)
}

/// Hidden instance attribute holding a `threading.local` value's per-thread
/// dictionaries, keyed by thread id.
const LOCAL_STORAGE: &str = "\u{0}thread_local";

/// The cached `threading.local` class, carrying the per-thread attribute
/// protocol. `local()` returns an instance of it.
fn threading_local_class() -> i64 {
    const KEY: &str = "threading.local.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let signature = |parameters: &[&str]| {
        parameters
            .iter()
            .map(|name| value::ParamMeta {
                name: (*name).to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            })
            .collect::<Vec<_>>()
    };
    let getattr = value::function_new(
        local_getattr_entry as *const () as usize,
        2,
        "local.__getattr__".to_string(),
    );
    value::function_set_signature(getattr, signature(&["self", "name"]));
    let setattr = value::function_new(
        local_setattr_entry as *const () as usize,
        3,
        "local.__setattr__".to_string(),
    );
    value::function_set_signature(setattr, signature(&["self", "name", "value"]));
    let delattr = value::function_new(
        local_delattr_entry as *const () as usize,
        2,
        "local.__delattr__".to_string(),
    );
    value::function_set_signature(delattr, signature(&["self", "name"]));
    let roots = heap::root_values(&[getattr, setattr, delattr]);
    let class = value::class_new_full(
        "local".to_string(),
        NONE,
        vec![
            (
                "__getattr__".to_string(),
                getattr,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "__setattr__".to_string(),
                setattr,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "__delattr__".to_string(),
                delattr,
                hydro_ir::MethodKind::Normal,
            ),
        ],
        vec![("__hydro_threading_local__".to_string(), value::TRUE)],
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// The per-thread dictionary table of a `threading.local` instance.
fn local_storage(instance: i64, create: bool) -> i64 {
    // Two threads touching a fresh local must agree on one table.
    let _graph = crate::heap::graph_lock();
    if let Some(storage) = value::instance_attr(instance, LOCAL_STORAGE) {
        if storage != NONE {
            return storage;
        }
    }
    if !create {
        return NONE;
    }
    let storage = value::dict_new(Vec::new());
    let roots = heap::root_values(&[storage]);
    value::instance_setattr(instance, LOCAL_STORAGE.to_string(), storage);
    heap::release_roots(roots);
    storage
}

/// The calling thread's dictionary inside a `threading.local` value, created
/// on first access.
fn local_thread_dict(storage: i64) -> i64 {
    // The table is shared by every thread that touched the local: the
    // membership test, the read and the first-access insert must be one
    // step, or a concurrent insert makes `in` and the lookup disagree
    // (`KeyError: <thread id>` inside `asyncio.events._get_running_loop`).
    let _graph = crate::heap::graph_lock();
    let ident = crate::core::ops::int_result(heap::current_thread_id());
    let roots = heap::root_values(&[ident]);
    if ops::binop(ops::OP_IN, ident, storage) == TRUE {
        let dict = crate::container::subscript(storage, ident);
        heap::release_roots(roots);
        return dict;
    }
    let dict = value::dict_new(Vec::new());
    let dict_roots = heap::root_values(&[dict]);
    crate::container::dict_set(storage, ident, dict);
    heap::release_roots(dict_roots);
    heap::release_roots(roots);
    dict
}

/// The calling thread's binding for `name` on a `threading.local` subclass,
/// if this thread stored one. A local's per-thread attributes precede class
/// attributes on lookup (CPython's `_thread._local` implements
/// `__getattribute__`, not only `__getattr__`).
pub(crate) fn local_thread_attribute(instance: i64, name: &str) -> Option<i64> {
    let storage = local_storage(instance, false);
    if storage == NONE {
        return None;
    }
    let dict = local_thread_dict(storage);
    value::as_dict(dict).and_then(|entries| {
        entries
            .iter()
            .find(|(key, _)| value::as_str(*key) == Some(name))
            .map(|(_, item)| *item)
    })
}

/// `threading.local.__getattr__`: reads the calling thread's binding, raising
/// `AttributeError` when this thread never set it (CPython's `_thread._local`).
extern "C" fn local_getattr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, name)`.
    let (instance, name_value) = unsafe { (*argv, *argv.add(1)) };
    let Some(name) = value::as_str(name_value) else {
        return exc::raise_with_message(TYPE_ERROR, "attribute name must be string");
    };
    let storage = local_storage(instance, false);
    if storage != NONE {
        let dict = local_thread_dict(storage);
        if ops::binop(ops::OP_IN, name_value, dict) == TRUE {
            return crate::container::subscript(dict, name_value);
        }
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'_thread._local' object has no attribute '{name}'"),
    )
}

/// `threading.local.__setattr__`: stores into the calling thread's dictionary.
extern "C" fn local_setattr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, name, value)`.
    let (instance, name_value, new_value) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    if value::as_str(name_value).is_none() {
        return exc::raise_with_message(TYPE_ERROR, "attribute name must be string");
    }
    let storage = local_storage(instance, true);
    let dict = local_thread_dict(storage);
    crate::container::dict_set(dict, name_value, new_value);
    NONE
}

/// `threading.local.__delattr__`: drops the calling thread's binding.
extern "C" fn local_delattr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, name)`.
    let (instance, name_value) = unsafe { (*argv, *argv.add(1)) };
    let Some(name) = value::as_str(name_value) else {
        return exc::raise_with_message(TYPE_ERROR, "attribute name must be string");
    };
    let storage = local_storage(instance, false);
    if storage != NONE {
        let dict = local_thread_dict(storage);
        if ops::binop(ops::OP_IN, name_value, dict) == TRUE {
            crate::container::delete_subscript(dict, name_value);
            return NONE;
        }
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'_thread._local' object has no attribute '{name}'"),
    )
}

/// `threading.Lock`: the module attribute is CPython's `_thread` lock type,
/// whose `__name__` is `lock`. The callable still dispatches to the native
/// `Lock` constructor.
fn threading_lock_function() -> i64 {
    const KEY: &str = "threading.Lock.function";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let function = value::native_function_new("threading", "Lock", 0);
    value::function_override_name(function, "lock");
    globals::registry_set(KEY, function);
    function
}

/// `threading`'s class-valued and runtime-materialised constants.
fn threading_constant(name: &str) -> Option<i64> {
    match name {
        // `threading.local` carries the per-thread attribute protocol; it is
        // also a base class for subclasses (`class X(threading.local)`).
        "local" => Some(threading_local_class()),
        "BrokenBarrierError" => Some(broken_barrier_class()),
        "_dangling" => Some(threading_dangling()),
        "_active" => Some(threading_active()),
        // `threading.TIMEOUT_MAX`, matching CPython's `PY_TIMEOUT_MAX` seconds.
        "TIMEOUT_MAX" => Some(value::float_new(9_223_372_036.854_775)),
        // `threading._PyRLock` is the pure-Python reentrant lock class; Hydro
        // has one native reentrant lock, exposed under that name so the
        // official lock-protocol tests run. `_CRLock` is `None`: there is no
        // separate C lock type to subclass.
        "_PyRLock" => Some(value::native_function_new("threading", "RLock", 0)),
        "_CRLock" => Some(NONE),
        _ => None,
    }
}

/// `threading`'s class attributes: the constructors are declared by the spec
/// as functions, but the module value must expose the cached classes.
fn threading_getattr(name: &str) -> Option<i64> {
    match name {
        // Hydro threads expose the runtime ident as `native_id` without a
        // separate `_set_native_id` bootstrap step.
        "_HAVE_THREAD_NATIVE_ID" => Some(FALSE),
        // The module value is the class (so `hasattr(threading.Thread,
        // "start")`, `isinstance` and subclassing work); calls still lower to
        // the same module dispatch and construct through it.
        "Thread" => Some(thread_class()),
        "Barrier" => Some(barrier_class()),
        "Condition" => Some(condition_class()),
        "Semaphore" => Some(semaphore_class(false)),
        "BoundedSemaphore" => Some(semaphore_class(true)),
        // CPython's `threading.Lock` is `_thread.LockType`, whose `__name__` is
        // `lock`; the callable still constructs a native lock.
        "Lock" => Some(threading_lock_function()),
        _ => None,
    }
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(threading_call),
    call_kw: Some(threading_call_kw),
    constant: Some(threading_constant),
    getattr: Some(threading_getattr),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

