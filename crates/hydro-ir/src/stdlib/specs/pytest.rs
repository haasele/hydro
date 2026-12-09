//! `pytest` stdlib module spec.

use super::super::prelude::*;

/// `pytest`: the Hydro test runner's native support module.
///
/// Decorators (`fixture`, `mark.*`) are recognised and ignored by the
/// frontend, so only the runtime helpers have real implementations. The
/// `_`-prefixed entries are internal hooks used by generated wrappers.
pub static PYTEST: ModuleSpec = ModuleSpec {
    name: "pytest",
    functions: &[
        // `pytest.main(*args, **kwargs)` accepts any session argument list.
        // Hydro has no in-process session, so the runtime accepts the call
        // unchanged and rejects it at run time with `NotImplementedError`.
        kw_dynamic("main", 0, usize::MAX, Type::None, &[]),
        kw("raises", 1, 2, Type::Any, &["expected", "match"]),
        kw("approx", 1, 3, Type::Any, &["expected", "rel", "abs"]),
        kw("fail", 0, 1, Type::None, &["msg"]),
        kw("skip", 0, 1, Type::None, &["reason"]),
        kw("xfail", 0, 1, Type::None, &["reason"]),
        f("fixture", 0, 1, Type::Any),
        f("_fixture_resolve", 1, 1, Type::Any),
        f("_fixture_module", 2, 2, Type::Any),
        f("_xfail", 0, 1, Type::None),
        f("_identity", 0, usize::MAX, Type::Any),
        f("_raises_enter", 1, 1, Type::Any),
        f("_raises_exit", 4, 4, Type::Bool),
        f("_approx_eq", 2, 2, Type::Bool),
        // Builtin fixture bodies.
        f("_fixture_builtin", 1, 1, Type::Any),
        f("_request_addfinalizer", 2, 2, Type::None),
        f("_request_getfixturevalue", 2, 2, Type::Any),
        f("_request_getoption", 2, 3, Type::Any),
        // `MonkeyPatch` method bodies (receiver first).
        f("_monkeypatch_setattr", 4, 5, Type::None),
        f("_monkeypatch_delattr", 3, 4, Type::None),
        f("_monkeypatch_setitem", 4, 4, Type::None),
        f("_monkeypatch_delitem", 3, 4, Type::None),
        f("_monkeypatch_setenv", 3, 4, Type::None),
        f("_monkeypatch_delenv", 2, 3, Type::None),
        f("_monkeypatch_chdir", 2, 2, Type::None),
        f("_monkeypatch_syspath_prepend", 2, 2, Type::None),
        f("_monkeypatch_undo", 1, 1, Type::None),
        // `capsys`/`capsysbinary`/`capfd` capture object bodies.
        f("_capsys_readouterr", 1, 1, Type::Any),
        f("_capsys_close", 1, 1, Type::None),
        // `caplog` fixture and `LogCaptureHandler` bodies.
        f("_caplog_set_level", 2, 3, Type::None),
        f("_caplog_at_level", 2, 4, Type::Any),
        f("_caplog_clear", 1, 1, Type::None),
        f("_caplog_close", 1, 1, Type::None),
        f("_caplog_handle", 2, 2, Type::Bool),
        f("_caplog_records", 1, 1, Type::Any),
        f("_caplog_messages", 1, 1, Type::Any),
        f("_caplog_text", 1, 1, Type::Str),
        f("_caplog_at_enter", 1, 1, Type::None),
        f("_caplog_at_exit", 1, 4, Type::Bool),
    ],
    constants: &[c("mark", Type::Any)],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn pytest_main_accepts_a_full_session_argument_list() {
        let main = function("pytest", "main").expect("pytest.main");
        assert_eq!(main.min_args, 0);
        assert_eq!(main.max_args, usize::MAX);
        assert_eq!(main.ret, Type::None);
        assert!(
            main.params.is_empty(),
            "pytest.main(*args, **kwargs) declares no fixed parameters"
        );
        assert!(
            main.dynamic_keywords,
            "pytest.main(*args, **kwargs) forwards every keyword to the runtime"
        );
    }
}
