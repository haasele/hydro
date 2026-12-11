//! `unittest` stdlib module spec.

use super::super::prelude::*;

/// `unittest`: the minimal test runner used by the compatibility corpus.
///
/// `TestCase` and `TestSuite` are native classes whose methods are dispatched
/// by the runtime; `main()` runs every registered test case. The `_`-prefixed
/// functions are internal runtime hooks and are not part of the Python-visible
/// API.
pub static UNITTEST: ModuleSpec = ModuleSpec {
    name: "unittest",
    functions: &[
        // `main(*args, **kwargs)` runs the registered tests; the arguments are
        // accepted for CPython compatibility (`verbosity`, `argv`, ...).
        kw_dynamic("main", 0, usize::MAX, Type::Any, &[]),
        // Skip / expected-failure decorators. `skip` is callable both as
        // `@skip(reason)` and as the bare `@skip` decorator.
        f("expectedFailure", 1, 1, Type::Any),
        f("skip", 1, 1, Type::Any),
        // Module-level cleanup helpers (`unittest/addModuleCleanup` & co. are
        // re-exported from `unittest.case` by `unittest/__init__.py`).
        kw_dynamic("addModuleCleanup", 1, usize::MAX, Type::None, &["function"]),
        f("doModuleCleanups", 0, 0, Type::None),
        f("enterModuleContext", 1, 1, Type::Any),
        // `TestCase.addClassCleanup`/`doClassCleanups`/`enterClassContext`
        // are class methods in CPython; the runtime dispatches them through
        // this same table with the receiver (`cls`) as the first argument.
        kw_dynamic("addClassCleanup", 2, usize::MAX, Type::None, &["function"]),
        f("doClassCleanups", 1, 1, Type::None),
        f("enterClassContext", 2, 2, Type::Any),
        // `skipIf(condition, reason)` / `skipUnless(condition, reason)` are
        // usually called with `reason` by name; the frontend binds both
        // parameter names into their positional slots.
        kw("skipIf", 2, 2, Type::Any, &["condition", "reason"]),
        kw("skipUnless", 2, 2, Type::Any, &["condition", "reason"]),
        f("_skip_apply", 3, 3, Type::Any),
        f("_identity", 1, 1, Type::Any),
        f("_three_way_cmp", 2, 2, Type::Int),
        f("_case_marker", 1, 1, Type::None),
        f("_assert_has_attr", 3, 4, Type::None),
        f("_assert_in", 3, 4, Type::None),
        f("_assert_equal", 3, 4, Type::None),
        f("_assert_true", 2, 2, Type::None),
        f("_assert_false", 2, 2, Type::None),
        f("_assert_is", 3, 3, Type::None),
        f("_fail", 1, 2, Type::None),
    ],
    // The framework classes are native class values (their methods are
    // runtime-only qualified names), so reads resolve them directly;
    // `Type::Any` keeps subclassing and construction lowering to the runtime.
    constants: &[
        c("TestCase", Type::Any),
        c("TestSuite", Type::Any),
        c("BaseTestSuite", Type::Any),
        c("TestResult", Type::Any),
        c("TextTestResult", Type::Any),
        c("TextTestRunner", Type::Any),
        c("TestLoader", Type::Any),
        c("TestProgram", Type::Any),
        c("defaultTestLoader", Type::Any),
        c("SkipTest", Type::Any),
        // Nested modules. `util` and `result` are native submodules; `mock` is
        // the vendored CPython `unittest/mock.py` compiled ahead of time under
        // its dotted name even though the native parent has no `__path__`.
        c("util", Type::Any),
        c("result", Type::Any),
        c("mock", Type::Any),
    ],
};

