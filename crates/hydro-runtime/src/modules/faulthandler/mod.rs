//! `faulthandler`: the enable/disable toggle Hydro can honour.
//!
//! Hydro installs no fatal-signal handler, so `enable`/`disable` record the
//! requested state and `is_enabled` reports it. That is the contract
//! `test.support.disable_faulthandler` relies on when it saves and restores
//! the setting around a subprocess check.

use super::ModuleDef;
use super::*;

/// Process-wide `faulthandler` enable state.
///
/// CPython installs fatal-signal handlers in `enable` and removes them in
/// `disable`; Hydro has no fault-reporting handler to install, so the toggle
/// records the requested state instead. It is real state: `is_enabled` reports
/// what the last `enable`/`disable` call selected, which is the contract
/// `test.support.disable_faulthandler` relies on when it saves and restores
/// the setting around a subprocess check. No fault report is produced, because
/// no handler runs.
static FAULTHANDLER_ENABLED: AtomicBool = AtomicBool::new(false);

/// Dispatches a native `faulthandler` function.
///
/// `enable(file=..., all_threads=...)` accepts its documented arguments; with
/// no handler installed they do not select a destination, and the call only
/// arms the enabled state.
fn faulthandler_call(function: &str, _args: &[i64]) -> i64 {
    match function {
        "enable" => {
            FAULTHANDLER_ENABLED.store(true, Ordering::Release);
            NONE
        }
        "disable" => {
            FAULTHANDLER_ENABLED.store(false, Ordering::Release);
            NONE
        }
        "is_enabled" => value::bool_value(FAULTHANDLER_ENABLED.load(Ordering::Acquire)),
        _ => missing_attribute("faulthandler", function),
    }
}

/// Keyword adapter for the legacy `dispatch_kw` arm: the declared parameter
/// names of `enable` were already bound into their positional slots, so any
/// name left over belongs to no parameter.
fn faulthandler_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "faulthandler.{function}() got an unexpected keyword argument '{name}'"
            ),
        );
    }
    faulthandler_call(function, args)
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(faulthandler_call),
    call_kw: Some(faulthandler_call_kw),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
