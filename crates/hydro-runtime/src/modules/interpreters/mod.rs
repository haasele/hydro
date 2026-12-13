//! `_interpreters` / `_interpqueues`: the CPython 3.14 subinterpreter APIs.
//!
//! Hydro runs one interpreter per process and has no subinterpreter support.
//! The stdlib's `concurrent.interpreters` package imports these modules (and
//! `anyio.to_interpreter` imports that package), so the surface must exist:
//! the exception classes and the identity/query helpers are real, while
//! creating or driving a subinterpreter raises the module's own
//! `InterpreterError`/`QueueError` instead of pretending to work.

use super::ModuleDef;

use crate::exc::{self, EXCEPTION, TYPE_ERROR};
use crate::heap;
use crate::value::{self, NONE};

const WHENCE_UNKNOWN: i64 = 0;
const WHENCE_RUNTIME: i64 = 1;

/// The one interpreter this process has.
const MAIN_INTERPRETER: i64 = 0;

fn int_value(number: i64) -> i64 {
    value::encode_int(number).unwrap_or_else(|| value::bigint_new(number.into()))
}

fn cached_class(key: &str, name: &str, base: i64) -> i64 {
    if let Some(class) = crate::core::globals::registry_get(key) {
        return class;
    }
    let class = value::class_new(name.to_string(), base, Vec::new());
    crate::core::globals::registry_set(key, class);
    class
}

fn interpreter_error_class() -> i64 {
    cached_class(
        "_interpreters.InterpreterError",
        "InterpreterError",
        exc::exception_class(EXCEPTION),
    )
}

fn interpreter_not_found_class() -> i64 {
    cached_class(
        "_interpreters.InterpreterNotFoundError",
        "InterpreterNotFoundError",
        interpreter_error_class(),
    )
}

fn not_shareable_class() -> i64 {
    cached_class(
        "_interpreters.NotShareableError",
        "NotShareableError",
        exc::exception_class(TYPE_ERROR),
    )
}

fn buffer_view_class() -> i64 {
    cached_class(
        "_interpreters.CrossInterpreterBufferView",
        "CrossInterpreterBufferView",
        NONE,
    )
}

fn queue_error_class() -> i64 {
    cached_class(
        "_interpqueues.QueueError",
        "QueueError",
        exc::exception_class(EXCEPTION),
    )
}

fn queue_not_found_class() -> i64 {
    cached_class(
        "_interpqueues.QueueNotFoundError",
        "QueueNotFoundError",
        queue_error_class(),
    )
}

/// Raises an instance of `class` carrying `message`.
fn raise_instance(class: i64, message: &str) -> i64 {
    let argument = value::str_alloc(message.to_string());
    let roots = heap::root_values(&[argument]);
    let instance = crate::builtins::call(class, 1, &argument as *const i64);
    heap::release_roots(roots);
    if exc::pending() {
        return instance;
    }
    exc::raise_value(instance)
}

fn unsupported_interpreters() -> i64 {
    raise_instance(
        interpreter_error_class(),
        "subinterpreters are not supported by Hydro",
    )
}

fn unsupported_queues() -> i64 {
    raise_instance(
        queue_error_class(),
        "cross-interpreter queues are not supported by Hydro",
    )
}

fn interpreter_id(args: &[i64]) -> Option<i64> {
    let value = args.first().copied()?;
    if value::as_bigint(value).is_some() {
        return None;
    }
    value::as_integer(value)
}

fn is_shareable(argument: i64) -> bool {
    value::as_str(argument).is_some()
        || value::as_bytes(argument).is_some()
        || value::as_bigint(argument).is_some()
        || value::as_integer(argument).is_some()
        || matches!(argument, value::NONE | value::TRUE | value::FALSE)
}

fn main_tuple() -> i64 {
    value::tuple_new(vec![int_value(MAIN_INTERPRETER), int_value(WHENCE_RUNTIME)])
}

fn list_all_interpreters() -> i64 {
    let tuple = main_tuple();
    let roots = heap::root_values(&[tuple]);
    let list = value::list_new(vec![tuple]);
    heap::release_roots(roots);
    list
}

fn interpreter_function(module: &str, function: &str, args: &[i64]) -> i64 {
    match function {
        "is_shareable" => value::bool_value(args.first().copied().is_some_and(is_shareable)),
        "get_current" | "get_main" => main_tuple(),
        "list_all" => list_all_interpreters(),
        "whence" => match interpreter_id(args) {
            Some(MAIN_INTERPRETER) => int_value(WHENCE_RUNTIME),
            Some(_) | None => raise_instance(
                interpreter_not_found_class(),
                "interpreter not found",
            ),
        },
        // A refcount around the main interpreter is a no-op: it cannot be
        // destroyed.
        "incref" | "decref" => NONE,
        "is_running" => value::bool_value(interpreter_id(args) == Some(MAIN_INTERPRETER)),
        _ => {
            let _ = module;
            unsupported_interpreters()
        }
    }
}

fn queue_function(function: &str, _args: &[i64]) -> i64 {
    match function {
        // The stdlib registers its heap types with the C module at import.
        "_register_heap_types" => NONE,
        // The queue id table is empty, so every query is a lookup failure.
        "get_count" | "get_maxsize" | "get_queue_defaults" | "is_full" => {
            raise_instance(queue_not_found_class(), "queue not found")
        }
        _ => unsupported_queues(),
    }
}

/// `module.function(...)` dispatch.
pub(crate) fn call_module(module: &str, function: &str, args: &[i64]) -> i64 {
    match module {
        "_interpreters" => interpreter_function(module, function, args),
        "_interpqueues" => queue_function(function, args),
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module '{module}' has no attribute '{function}'"),
        ),
    }
}

/// Module constants: the exception classes and the `whence` codes.
pub(crate) fn constant_module(module: &str, name: &str) -> Option<i64> {
    match module {
        "_interpreters" => Some(match name {
            "InterpreterError" => interpreter_error_class(),
            "InterpreterNotFoundError" => interpreter_not_found_class(),
            "NotShareableError" => not_shareable_class(),
            "CrossInterpreterBufferView" => buffer_view_class(),
            "WHENCE_UNKNOWN" => int_value(WHENCE_UNKNOWN),
            "WHENCE_RUNTIME" => int_value(WHENCE_RUNTIME),
            "WHENCE_LEGACY_CAPI" => int_value(2),
            "WHENCE_CAPI" => int_value(3),
            "WHENCE_XI" => int_value(4),
            "WHENCE_STDLIB" => int_value(5),
            _ => return None,
        }),
        "_interpqueues" => Some(match name {
            "QueueError" => queue_error_class(),
            "QueueNotFoundError" => queue_not_found_class(),
            _ => return None,
        }),
        _ => None,
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    constant_module: Some(constant_module),
    ..ModuleDef::EMPTY
};
