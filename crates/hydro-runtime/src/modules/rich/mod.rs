//! `rich.status`: minimal native stand-in for the `rich` status spinner.

use super::ModuleDef;
use super::*;

/// Minimal native `rich.status` implementation.
///
/// `Status` is materialized as a user instance whose methods are native
/// functions. The object stores the status text and the console; `with`
/// protocol and update/start/stop are the parts used by report-style tools.
fn rich_status_class() -> i64 {
    let methods = vec![
        (
            "__enter__".to_string(),
            value::native_function_new("rich.status", "_status_enter", 1),
        ),
        (
            "__exit__".to_string(),
            value::native_function_new("rich.status", "_status_exit", 4),
        ),
        (
            "start".to_string(),
            value::native_function_new("rich.status", "_status_start", 1),
        ),
        (
            "stop".to_string(),
            value::native_function_new("rich.status", "_status_stop", 1),
        ),
        (
            "update".to_string(),
            value::native_function_new("rich.status", "_status_update", 3),
        ),
    ];
    value::class_new("Status".to_string(), NONE, methods)
}

fn rich_status_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "Status" => {
            let instance = value::instance_new(rich_status_class());
            if let Some(&status) = args.first() {
                value::instance_setattr(instance, "status".to_string(), status);
            }
            if let Some(&console) = args.get(1) {
                value::instance_setattr(instance, "console".to_string(), console);
            }
            instance
        }
        "_status_enter" => args.first().copied().unwrap_or(NONE),
        "_status_exit" | "_status_start" | "_status_stop" | "_status_update" => NONE,
        _ => missing_attribute("rich.status", function),
    }
}

/// Entry point consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(rich_status_call),
    ..ModuleDef::EMPTY
};
