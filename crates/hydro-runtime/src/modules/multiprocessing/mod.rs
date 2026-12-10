use super::ModuleDef;
use super::*;
use crate::modules::_thread::{
    argument_sequence, callable_argument, default_process_counter, maxsize_argument, optional,
    thread_name,
};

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
        "get_start_method" => value::str_alloc(process::get_start_method()),
        "get_context" => module_value_by_name("multiprocessing"),
        "set_start_method" => {
            let Some(method) = value::as_str(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "set_start_method() argument must be str, not {}",
                        value::type_name(args[0])
                    ),
                );
            };
            match process::set_start_method(method) {
                Ok(()) => NONE,
                Err(message) => exc::raise_with_message(RUNTIME_ERROR, &message),
            }
        }
        _ => missing_attribute("multiprocessing", function),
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
    if module != "multiprocessing" || name != "context" {
        return None;
    }
    Some(
        registry_lookup("multiprocessing.context")
            .unwrap_or_else(|| module_value_by_name("multiprocessing.context")),
    )
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(multiprocessing_call),
    getattr_module: Some(multiprocessing_getattr),
    ..ModuleDef::EMPTY
};
