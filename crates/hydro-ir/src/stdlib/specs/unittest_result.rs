//! `unittest.result` stdlib module spec.

use super::super::prelude::*;

/// `unittest.result`: the result/runner classes `unittest` exposes from its
/// `result.py`/`runner.py` modules.
///
/// Hydro implements `TestResult`, `TextTestResult` and `TextTestRunner`
/// natively (see `modules::unittest`), so the submodule re-exports those
/// class values and the `failfast` decorator instead of loading CPython's
/// `Lib/unittest/result.py`. `from unittest.result import TestResult` and
/// `unittest.result.TestResult` therefore observe the same class object as
/// `unittest.TestResult`.
pub static UNITTEST_RESULT: ModuleSpec = ModuleSpec {
    name: "unittest.result",
    functions: &[f("failfast", 1, 1, Type::Any)],
    constants: &[
        c("TestResult", Type::Any),
        c("TextTestResult", Type::Any),
        c("TextTestRunner", Type::Any),
    ],
};

