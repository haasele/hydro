//! `atexit`: LIFO shutdown callbacks, and the shutdown sequence of a program.
//!
//! `register` appends a callback with its arguments, `unregister` removes every
//! registration of a callback, and `_run_exitfuncs` runs the callbacks from the
//! last one to the first and then drops them.
//!
//! An exception raised by a callback goes to `sys.unraisablehook`; the remaining
//! callbacks still run.
//!
//! The callbacks live in a Python list held by the runtime registry, so any
//! thread may register one and the main thread can run it. Every change is one
//! list operation; no Rust lock is held while Python code or a collection runs.
//!
//! [`shutdown`] is what a program runs after its main module, in the order of
//! CPython's `Py_FinalizeEx`: `threading._register_atexit` callbacks, joining
//! the non-daemon threads, `atexit` callbacks, flushing the standard streams.

use super::ModuleDef;

use crate::builtins;
use crate::exc::{self, ATTRIBUTE_ERROR, TYPE_ERROR};
use crate::core::globals;
use crate::heap;
use crate::value::{self, NONE};

/// One stack of callbacks, named by its registry key.
#[derive(Clone, Copy)]
pub(crate) enum Stack {
    /// `atexit.register`.
    Process,
    /// `threading._register_atexit`: runs before the threads are joined.
    Threading,
}

impl Stack {
    fn key(self) -> &'static str {
        match self {
            Stack::Process => "atexit.callbacks",
            Stack::Threading => "atexit.threading_callbacks",
        }
    }

    /// The list of `(function, call)` pairs, `None` before the first use.
    /// `call` takes no arguments; it is `function` or a partial of it.
    fn list(self) -> Option<i64> {
        globals::registry_get(self.key())
    }

    fn len(self) -> usize {
        self.list()
            .and_then(value::as_list)
            .map_or(0, |entries| entries.len())
    }

    /// Removes the entry at `index` and returns it, `None` when it is gone.
    fn take(self, index: usize) -> Option<i64> {
        let list = self.list()?;
        if index >= self.len() {
            return None;
        }
        let index = crate::ops::int_result(index as i64);
        let entry = crate::core::methods::call(list, b"pop".as_ptr(), 3, 1, &index);
        if exc::pending() {
            // Another thread emptied the list in between.
            exc::clear();
            return None;
        }
        Some(entry)
    }

    /// Registers `args[0]` to be called with the remaining arguments and
    /// `keywords`, and returns it.
    pub(crate) fn register(self, args: &[i64], keywords: &[(String, i64)]) -> i64 {
        let Some((&function, rest)) = args.split_first() else {
            return exc::raise_with_message(TYPE_ERROR, "register() requires a callable");
        };
        if !value::truthy(builtins::callable(function)) {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "the first argument must be callable, not {}",
                    value::type_name(function)
                ),
            );
        }
        let roots = heap::root_values(args);
        let call = if rest.is_empty() && keywords.is_empty() {
            function
        } else {
            value::partial_new_with_keywords(function, rest.to_vec(), keywords.to_vec())
        };
        heap::root_values(&[call]);
        let entry = value::tuple_new(vec![function, call]);
        heap::root_values(&[entry]);
        let list = self.list().unwrap_or_else(|| {
            let list = value::list_new(Vec::new());
            globals::registry_set(self.key(), list);
            list
        });
        crate::container::list_append(list, entry);
        heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
        function
    }

    /// Drops every entry without calling it.
    fn clear(self) {
        if self.list().is_some() {
            globals::registry_set(self.key(), value::list_new(Vec::new()));
        }
    }

    /// Calls every entry, the last one first, then drops them all. Like
    /// CPython this walks a snapshot: a callback registered by a callback is
    /// dropped without being called.
    fn run(self) {
        let Some(entries) = self.list().and_then(value::as_list).map(|e| e.to_vec()) else {
            return;
        };
        let roots = heap::root_values(&entries);
        for entry in entries.into_iter().rev() {
            let Some(&[function, call]) = value::as_tuple(entry) else {
                continue;
            };
            builtins::call(call, 0, std::ptr::null());
            if exc::pending() {
                let error = exc::pending_value();
                let error_roots = heap::root_values(&[error]);
                exc::clear();
                let context =
                    format!("Exception ignored in atexit callback {}", value::repr(function));
                exc::report_unraisable(error, NONE, &context);
                heap::release_roots(error_roots);
            }
        }
        heap::release_roots(roots);
        self.clear();
    }
}

/// `atexit.unregister(func)`: removes every registration equal to `func`.
fn unregister(function: i64) -> i64 {
    for index in (0..Stack::Process.len()).rev() {
        let registered = Stack::Process
            .list()
            .and_then(value::as_list)
            .and_then(|entries| entries.get(index).copied())
            .and_then(value::as_tuple)
            .and_then(|entry| entry.first().copied());
        let Some(registered) = registered else {
            continue;
        };
        let equal = registered == function || crate::ops::rich_equals(registered, function);
        if exc::pending() {
            return NONE;
        }
        if equal {
            Stack::Process.take(index);
        }
    }
    NONE
}

/// `threading._shutdown()`: runs the `threading` callbacks, which stop the
/// workers of executors, then waits for the non-daemon threads.
pub(crate) fn shutdown_threads() {
    Stack::Threading.run();
    super::_thread::join_non_daemon();
}

/// Finishes the program after its main module, whatever its outcome was. The
/// caller has already reported an uncaught exception.
pub(crate) fn shutdown() {
    shutdown_threads();
    Stack::Process.run();
    crate::process::flush_stdio();
}

/// Dispatches a native `atexit` function. Arity is enforced by the spec.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    call_kw(function, args, &[])
}

fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "register" => Stack::Process.register(args, keywords),
        "unregister" => unregister(args.first().copied().unwrap_or(NONE)),
        "_run_exitfuncs" => {
            Stack::Process.run();
            NONE
        }
        "_clear" => {
            Stack::Process.clear();
            NONE
        }
        "_ncallbacks" => crate::ops::int_result(Stack::Process.len() as i64),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'atexit' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests {
    use super::*;

    /// A forked child keeps the callbacks of its parent, as in CPython.
    #[test]
    fn callbacks_survive_a_fork_until_they_are_cleared() {
        let _guard = heap::heap_reset_test_guard();
        exc::init();
        heap::reset();
        globals::reset();
        exc::clear();

        let function = value::native_function_new("atexit_test", "callback", 0);
        assert_eq!(Stack::Process.register(&[function], &[]), function);
        assert!(!exc::pending());

        heap::after_fork_child();
        assert_eq!(Stack::Process.len(), 1);
        assert_eq!(call("_clear", &[]), NONE);
        assert_eq!(Stack::Process.len(), 0);
        assert!(!exc::pending());
    }

    /// `obj.method` is a new object on every read, so identity is not enough.
    #[test]
    fn unregister_compares_by_equality() {
        let _guard = heap::heap_reset_test_guard();
        exc::init();
        heap::reset();
        globals::reset();
        exc::clear();

        let list = value::list_new(Vec::new());
        let method = || value::bound_method_new(list, "clear".to_string());
        Stack::Process.register(&[method()], &[]);
        Stack::Process.register(&[method()], &[]);
        assert_eq!(Stack::Process.len(), 2);
        unregister(method());
        assert_eq!(Stack::Process.len(), 0);
        assert!(!exc::pending());
    }

    /// Pillow registers a function of its C extension; every callable value is
    /// accepted, everything else is rejected.
    #[test]
    fn register_accepts_every_callable() {
        let _guard = heap::heap_reset_test_guard();
        exc::init();
        heap::reset();
        globals::reset();
        exc::clear();

        let bound = value::bound_method_new(value::list_new(Vec::new()), "clear".to_string());
        assert!(value::truthy(builtins::callable(bound)));
        assert_eq!(Stack::Process.register(&[bound], &[]), bound);
        assert!(!exc::pending());
        Stack::Process.register(&[NONE], &[]);
        assert!(exc::pending());
        exc::clear();
        call("_clear", &[]);
    }
}
