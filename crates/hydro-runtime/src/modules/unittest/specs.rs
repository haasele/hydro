//! `unittest` supplemental call specs.
//!
//! Native class-method bodies and module helpers the central spec table does
//! not model; the runtime dispatchers resolve them through `DEF.function_spec`.

use hydro_ir::stdlib;

use crate::modules::{
    native_dynamic_member, native_keyword_member, native_member, native_member_ret,
};

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "TestSuite.__init__",
        stdlib::FunctionSpec {
            name: "TestSuite.__init__",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &["self", "tests"],
            dynamic_keywords: false,
        },
    ),
    (
        "TestSuite.addTest",
        native_member_ret("TestSuite.addTest", 2, 2, hydro_ir::Type::None),
    ),
    (
        "TestSuite.addTests",
        native_member_ret("TestSuite.addTests", 2, 2, hydro_ir::Type::None),
    ),
    (
        "TestSuite.countTestCases",
        native_member_ret("TestSuite.countTestCases", 1, 1, hydro_ir::Type::Int),
    ),
    (
        "TestSuite.run",
        native_member("TestSuite.run", 2, 3),
    ),
    (
        "TestSuite.__call__",
        native_member("TestSuite.__call__", 1, 2),
    ),
    (
        "TestSuite.__iter__",
        native_member("TestSuite.__iter__", 1, 1),
    ),
    (
        "TestSuite.__len__",
        native_member_ret("TestSuite.__len__", 1, 1, hydro_ir::Type::Int),
    ),
    (
        "TestSuite.__repr__",
        native_member_ret("TestSuite.__repr__", 1, 1, hydro_ir::Type::Str),
    ),
    (
        "main",
        native_dynamic_member("main", 0, usize::MAX, &[]),
    ),
    (
        "expectedFailure",
        native_member("expectedFailure", 1, 1),
    ),
    ("skip", native_keyword_member("skip", 1, 1, &["reason"])),
    (
        "skipIf",
        native_keyword_member("skipIf", 2, 2, &["condition", "reason"]),
    ),
    (
        "skipUnless",
        native_keyword_member("skipUnless", 2, 2, &["condition", "reason"]),
    ),
    ("_skip_apply", native_member("_skip_apply", 3, 3)),
    ("_identity", native_member("_identity", 1, 1)),
    (
        "strclass",
        native_member("strclass", 1, 1),
    ),
    (
        "safe_repr",
        native_member("safe_repr", 1, 2),
    ),
    (
        "_count_diff_all_purpose",
        native_member("_count_diff_all_purpose", 2, 2),
    ),
    (
        "_count_diff_hashable",
        native_member("_count_diff_hashable", 2, 2),
    ),
    (
        "_three_way_cmp",
        native_member("_three_way_cmp", 2, 2),
    ),
    (
        "TestCase.__init__",
        native_keyword_member("TestCase.__init__", 1, 2, &["self", "methodName"]),
    ),
    (
        "TestCase.run",
        native_keyword_member("TestCase.run", 1, 2, &["self", "result"]),
    ),
    (
        "TestCase.__call__",
        native_member("TestCase.__call__", 1, 2),
    ),
    (
        "TestCase.debug",
        native_member("TestCase.debug", 1, 1),
    ),
    (
        "TestCase.setUp",
        native_member("TestCase.setUp", 1, 1),
    ),
    (
        "TestCase.tearDown",
        native_member("TestCase.tearDown", 1, 1),
    ),
    (
        "TestCase.addCleanup",
        native_dynamic_member("TestCase.addCleanup", 2, usize::MAX, &["self", "function"]),
    ),
    (
        "TestCase.doCleanups",
        native_member("TestCase.doCleanups", 1, 1),
    ),
    (
        "TestCase.setUpClass",
        native_member("TestCase.setUpClass", 1, 1),
    ),
    (
        "TestCase.tearDownClass",
        native_member("TestCase.tearDownClass", 1, 1),
    ),
    (
        "TestCase.addClassCleanup",
        native_dynamic_member(
            "TestCase.addClassCleanup",
            2,
            usize::MAX,
            &["self", "function"],
        ),
    ),
    (
        "TestCase.doClassCleanups",
        native_member("TestCase.doClassCleanups", 1, 1),
    ),
    (
        "TestCase.enterClassContext",
        native_member("TestCase.enterClassContext", 2, 2),
    ),
    (
        "TestCase.enterContext",
        native_member("TestCase.enterContext", 2, 2),
    ),
    (
        "TestCase.subTest",
        native_dynamic_member("TestCase.subTest", 1, 2, &["self", "msg"]),
    ),
    (
        "TestCase.skipTest",
        native_member("TestCase.skipTest", 1, 2),
    ),
    // Internal helpers `unittest.case` calls on `self`.
    (
        "TestCase._formatMessage",
        native_member("TestCase._formatMessage", 3, 3),
    ),
    (
        "TestCase._baseAssertEqual",
        native_member("TestCase._baseAssertEqual", 3, 3),
    ),
    (
        "TestCase._truncateMessage",
        native_member("TestCase._truncateMessage", 3, 3),
    ),
    (
        "TestCase.addTypeEqualityFunc",
        native_member("TestCase.addTypeEqualityFunc", 3, 3),
    ),
    ("TestCase.id", native_member("TestCase.id", 1, 1)),
    (
        "TestCase.shortDescription",
        native_member("TestCase.shortDescription", 1, 1),
    ),
    (
        "TestCase.__str__",
        native_member("TestCase.__str__", 1, 1),
    ),
    (
        "TestCase.__repr__",
        native_member("TestCase.__repr__", 1, 1),
    ),
    (
        "TestCase.__eq__",
        native_member("TestCase.__eq__", 2, 2),
    ),
    (
        "TestCase.__hash__",
        native_member("TestCase.__hash__", 1, 1),
    ),
    (
        "TestCase._callSetUp",
        native_member("TestCase._callSetUp", 1, 1),
    ),
    (
        "TestCase._callTestMethod",
        native_member("TestCase._callTestMethod", 2, 2),
    ),
    (
        "TestCase._callTearDown",
        native_member("TestCase._callTearDown", 1, 1),
    ),
    (
        "TestCase._callCleanup",
        native_member("TestCase._callCleanup", 2, 2),
    ),
    (
        "TestCase._addDuration",
        native_member("TestCase._addDuration", 3, 3),
    ),
    (
        "TestCase.countTestCases",
        native_member("TestCase.countTestCases", 1, 1),
    ),
    (
        "TestCase.defaultTestResult",
        native_member("TestCase.defaultTestResult", 1, 1),
    ),
    (
        "TestCase.assertEqual",
        native_keyword_member(
            "TestCase.assertEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertNotEqual",
        native_keyword_member(
            "TestCase.assertNotEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertTrue",
        native_keyword_member("TestCase.assertTrue", 2, 3, &["self", "expr", "msg"]),
    ),
    (
        "TestCase.assertFalse",
        native_keyword_member("TestCase.assertFalse", 2, 3, &["self", "expr", "msg"]),
    ),
    (
        "TestCase.assertIs",
        native_keyword_member(
            "TestCase.assertIs",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertIsNot",
        native_keyword_member(
            "TestCase.assertIsNot",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertIsNone",
        native_keyword_member("TestCase.assertIsNone", 2, 3, &["self", "expr", "msg"]),
    ),
    (
        "TestCase.assertIsNotNone",
        native_keyword_member("TestCase.assertIsNotNone", 2, 3, &["self", "expr", "msg"]),
    ),
    (
        "TestCase.assertIn",
        native_keyword_member(
            "TestCase.assertIn",
            3,
            4,
            &["self", "member", "container", "msg"],
        ),
    ),
    (
        "TestCase.assertNotIn",
        native_keyword_member(
            "TestCase.assertNotIn",
            3,
            4,
            &["self", "member", "container", "msg"],
        ),
    ),
    (
        "TestCase.assertIsInstance",
        native_keyword_member(
            "TestCase.assertIsInstance",
            3,
            4,
            &["self", "obj", "cls", "msg"],
        ),
    ),
    (
        "TestCase.assertNotIsInstance",
        native_keyword_member(
            "TestCase.assertNotIsInstance",
            3,
            4,
            &["self", "obj", "cls", "msg"],
        ),
    ),
    (
        "TestCase.assertGreater",
        native_keyword_member(
            "TestCase.assertGreater",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertGreaterEqual",
        native_keyword_member(
            "TestCase.assertGreaterEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertLess",
        native_keyword_member(
            "TestCase.assertLess",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertLessEqual",
        native_keyword_member(
            "TestCase.assertLessEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertAlmostEqual",
        native_keyword_member(
            "TestCase.assertAlmostEqual",
            3,
            6,
            &["self", "first", "second", "places", "msg", "delta"],
        ),
    ),
    (
        "TestCase.assertNotAlmostEqual",
        native_keyword_member(
            "TestCase.assertNotAlmostEqual",
            3,
            6,
            &["self", "first", "second", "places", "msg", "delta"],
        ),
    ),
    (
        "TestCase.assertRegex",
        native_keyword_member(
            "TestCase.assertRegex",
            3,
            4,
            &["self", "text", "expected_regex", "msg"],
        ),
    ),
    (
        "TestCase.assertNotRegex",
        native_keyword_member(
            "TestCase.assertNotRegex",
            3,
            4,
            &["self", "text", "expected_regex", "msg"],
        ),
    ),
    (
        "TestCase.assertCountEqual",
        native_keyword_member(
            "TestCase.assertCountEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertSequenceEqual",
        native_keyword_member(
            "TestCase.assertSequenceEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertListEqual",
        native_keyword_member(
            "TestCase.assertListEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertTupleEqual",
        native_keyword_member(
            "TestCase.assertTupleEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertSetEqual",
        native_keyword_member(
            "TestCase.assertSetEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertDictEqual",
        native_keyword_member(
            "TestCase.assertDictEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertMultiLineEqual",
        native_keyword_member(
            "TestCase.assertMultiLineEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.assertRaises",
        native_dynamic_member(
            "TestCase.assertRaises",
            2,
            usize::MAX,
            &["self", "expected_exception"],
        ),
    ),
    (
        "TestCase.assertRaisesRegex",
        native_dynamic_member(
            "TestCase.assertRaisesRegex",
            3,
            usize::MAX,
            &["self", "expected_exception", "expected_regex"],
        ),
    ),
    (
        "TestCase.assertHasAttr",
        native_keyword_member(
            "TestCase.assertHasAttr",
            3,
            4,
            &["self", "obj", "name", "msg"],
        ),
    ),
    (
        "TestCase.assertNotHasAttr",
        native_keyword_member(
            "TestCase.assertNotHasAttr",
            3,
            4,
            &["self", "obj", "name", "msg"],
        ),
    ),
    (
        "TestCase.fail",
        native_keyword_member("TestCase.fail", 1, 2, &["self", "msg"]),
    ),
    (
        "TestCase.assertIsSubclass",
        native_keyword_member(
            "TestCase.assertIsSubclass",
            3,
            4,
            &["self", "cls", "superclass", "msg"],
        ),
    ),
    (
        "TestCase.assertNotIsSubclass",
        native_keyword_member(
            "TestCase.assertNotIsSubclass",
            3,
            4,
            &["self", "cls", "superclass", "msg"],
        ),
    ),
    (
        "TestCase.assertWarns",
        native_dynamic_member(
            "TestCase.assertWarns",
            2,
            usize::MAX,
            &["self", "expected_warning"],
        ),
    ),
    (
        "TestCase.assertWarnsRegex",
        native_dynamic_member(
            "TestCase.assertWarnsRegex",
            3,
            usize::MAX,
            &["self", "expected_warning", "expected_regex"],
        ),
    ),
    (
        // CPython's private `_assertNotWarns` shares `assertWarns`' shape.
        "TestCase._assertNotWarns",
        native_dynamic_member(
            "TestCase._assertNotWarns",
            2,
            usize::MAX,
            &["self", "expected_warning"],
        ),
    ),
    (
        "TestCase.assertLogs",
        native_keyword_member("TestCase.assertLogs", 1, 3, &["self", "logger", "level"]),
    ),
    (
        "TestCase.assertNoLogs",
        native_keyword_member("TestCase.assertNoLogs", 1, 3, &["self", "logger", "level"]),
    ),
    (
        "TestCase.assertStartsWith",
        native_keyword_member(
            "TestCase.assertStartsWith",
            3,
            4,
            &["self", "s", "prefix", "msg"],
        ),
    ),
    (
        "TestCase.assertNotStartsWith",
        native_keyword_member(
            "TestCase.assertNotStartsWith",
            3,
            4,
            &["self", "s", "prefix", "msg"],
        ),
    ),
    (
        "TestCase.assertEndsWith",
        native_keyword_member(
            "TestCase.assertEndsWith",
            3,
            4,
            &["self", "s", "suffix", "msg"],
        ),
    ),
    (
        "TestCase.assertNotEndsWith",
        native_keyword_member(
            "TestCase.assertNotEndsWith",
            3,
            4,
            &["self", "s", "suffix", "msg"],
        ),
    ),
    (
        "TestCase.failIf",
        native_keyword_member("TestCase.failIf", 2, 3, &["self", "expr", "msg"]),
    ),
    (
        "TestCase.failUnless",
        native_keyword_member("TestCase.failUnless", 2, 3, &["self", "expr", "msg"]),
    ),
    (
        "TestCase.failIfEqual",
        native_keyword_member(
            "TestCase.failIfEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.failUnlessEqual",
        native_keyword_member(
            "TestCase.failUnlessEqual",
            3,
            4,
            &["self", "first", "second", "msg"],
        ),
    ),
    (
        "TestCase.failIfAlmostEqual",
        native_keyword_member(
            "TestCase.failIfAlmostEqual",
            3,
            6,
            &["self", "first", "second", "places", "msg", "delta"],
        ),
    ),
    (
        "TestCase.failUnlessAlmostEqual",
        native_keyword_member(
            "TestCase.failUnlessAlmostEqual",
            3,
            6,
            &["self", "first", "second", "places", "msg", "delta"],
        ),
    ),
    (
        "TestCase.failUnlessRaises",
        native_dynamic_member(
            "TestCase.failUnlessRaises",
            2,
            usize::MAX,
            &["self", "expected_exception"],
        ),
    ),
    (
        "_AssertWarnsContext.__enter__",
        native_member("_AssertWarnsContext.__enter__", 1, 1),
    ),
    (
        "_AssertWarnsContext.__exit__",
        native_member("_AssertWarnsContext.__exit__", 4, 4),
    ),
    (
        "_AssertLogsContext.__enter__",
        native_member("_AssertLogsContext.__enter__", 1, 1),
    ),
    (
        "_AssertLogsContext.__exit__",
        native_member("_AssertLogsContext.__exit__", 4, 4),
    ),
    (
        "_CapturingHandler.handle",
        native_member("_CapturingHandler.handle", 2, 2),
    ),
    (
        "TestResult.__init__",
        native_dynamic_member(
            "TestResult.__init__",
            1,
            4,
            &["self", "stream", "descriptions", "verbosity"],
        ),
    ),
    (
        "TestResult.startTest",
        native_member("TestResult.startTest", 2, 2),
    ),
    (
        "TestResult.stopTest",
        native_member("TestResult.stopTest", 2, 2),
    ),
    (
        "TestResult.startTestRun",
        native_member("TestResult.startTestRun", 1, 1),
    ),
    (
        "TestResult.stopTestRun",
        native_member("TestResult.stopTestRun", 1, 1),
    ),
    (
        "TestResult.addSuccess",
        native_member("TestResult.addSuccess", 2, 2),
    ),
    (
        "TestResult.addError",
        native_member("TestResult.addError", 3, 3),
    ),
    (
        "TestResult.addFailure",
        native_member("TestResult.addFailure", 3, 3),
    ),
    (
        "TestResult.addSubTest",
        native_member("TestResult.addSubTest", 4, 4),
    ),
    (
        "TestResult.addSkip",
        native_member("TestResult.addSkip", 3, 3),
    ),
    (
        "TestResult.addExpectedFailure",
        native_member("TestResult.addExpectedFailure", 3, 3),
    ),
    (
        "TestResult.addUnexpectedSuccess",
        native_member("TestResult.addUnexpectedSuccess", 2, 2),
    ),
    (
        "TestResult.addDuration",
        native_member("TestResult.addDuration", 3, 3),
    ),
    (
        "TestResult.wasSuccessful",
        native_member("TestResult.wasSuccessful", 1, 1),
    ),
    (
        "TestResult.stop",
        native_member("TestResult.stop", 1, 1),
    ),
    (
        "TestResult.printErrors",
        native_member("TestResult.printErrors", 1, 1),
    ),
    (
        "TestResult.__repr__",
        native_member("TestResult.__repr__", 1, 1),
    ),
    (
        "TestResult._exc_info_to_string",
        native_member("TestResult._exc_info_to_string", 3, 3),
    ),
    (
        "TextTestResult.__init__",
        native_dynamic_member(
            "TextTestResult.__init__",
            4,
            4,
            &["self", "stream", "descriptions", "verbosity"],
        ),
    ),
    (
        "TextTestResult.getDescription",
        native_member("TextTestResult.getDescription", 2, 2),
    ),
    (
        "TextTestResult.startTest",
        native_member("TextTestResult.startTest", 2, 2),
    ),
    (
        "TextTestResult._write_status",
        native_member("TextTestResult._write_status", 3, 3),
    ),
    (
        "TextTestResult.addSubTest",
        native_member("TextTestResult.addSubTest", 4, 4),
    ),
    (
        "TextTestResult.addSuccess",
        native_member("TextTestResult.addSuccess", 2, 2),
    ),
    (
        "TextTestResult.addError",
        native_member("TextTestResult.addError", 3, 3),
    ),
    (
        "TextTestResult.addFailure",
        native_member("TextTestResult.addFailure", 3, 3),
    ),
    (
        "TextTestResult.addSkip",
        native_member("TextTestResult.addSkip", 3, 3),
    ),
    (
        "TextTestResult.addExpectedFailure",
        native_member("TextTestResult.addExpectedFailure", 3, 3),
    ),
    (
        "TextTestResult.addUnexpectedSuccess",
        native_member("TextTestResult.addUnexpectedSuccess", 2, 2),
    ),
    (
        "TextTestResult.printErrors",
        native_member("TextTestResult.printErrors", 1, 1),
    ),
    (
        "TextTestResult.printErrorList",
        native_member("TextTestResult.printErrorList", 3, 3),
    ),
    (
        "TextTestRunner.__init__",
        native_dynamic_member(
            "TextTestRunner.__init__",
            1,
            usize::MAX,
            &[
                "self",
                "stream",
                "descriptions",
                "verbosity",
                "failfast",
                "buffer",
                "resultclass",
                "warnings",
                "tb_locals",
            ],
        ),
    ),
    (
        "TextTestRunner._makeResult",
        native_member("TextTestRunner._makeResult", 1, 1),
    ),
    (
        "TextTestRunner.run",
        native_member("TextTestRunner.run", 2, 2),
    ),
    (
        "TestLoader.__init__",
        native_member("TestLoader.__init__", 1, 1),
    ),
    (
        "TestLoader.getTestCaseNames",
        native_member("TestLoader.getTestCaseNames", 2, 2),
    ),
    (
        "TestLoader.loadTestsFromTestCase",
        native_member("TestLoader.loadTestsFromTestCase", 2, 2),
    ),
    (
        "TestLoader.loadTestsFromModule",
        native_keyword_member(
            "TestLoader.loadTestsFromModule",
            2,
            3,
            &["self", "module", "pattern"],
        ),
    ),
    (
        "TestLoader.loadTestsFromNames",
        native_member("TestLoader.loadTestsFromNames", 2, 3),
    ),
    (
        "TestLoader.loadTestsFromName",
        native_member("TestLoader.loadTestsFromName", 2, 3),
    ),
    (
        "TestLoader.discover",
        native_dynamic_member("TestLoader.discover", 2, usize::MAX, &[]),
    ),
    (
        "TestLoader._makeSuite",
        native_member("TestLoader._makeSuite", 2, 2),
    ),
    (
        "TestProgram.__init__",
        native_dynamic_member("TestProgram.__init__", 1, usize::MAX, &[]),
    ),
    (
        "TestProgram.runTests",
        native_member("TestProgram.runTests", 1, 1),
    ),
    (
        "TestProgram.parseArgs",
        native_member("TestProgram.parseArgs", 2, 2),
    ),
    // The loader's synthetic test case for import failures.
    (
        "_FailedTest.__init__",
        native_member("_FailedTest.__init__", 2, 2),
    ),
    (
        "_FailedTest.__getattr__",
        native_member("_FailedTest.__getattr__", 2, 2),
    ),
    (
        "_FailedTest.run",
        native_member("_FailedTest.run", 2, 2),
    ),
    (
        "_FailedTest.countTestCases",
        native_member("_FailedTest.countTestCases", 1, 1),
    ),
    (
        "_FailedTest.id",
        native_member("_FailedTest.id", 1, 1),
    ),
    (
        "_FailedTest.shortDescription",
        native_member("_FailedTest.shortDescription", 1, 1),
    ),
    (
        "_FailedTest.__str__",
        native_member("_FailedTest.__str__", 1, 1),
    ),
    (
        "_FailedTest.__repr__",
        native_member("_FailedTest.__repr__", 1, 1),
    ),
    (
        "_ErrorHolder.__init__",
        native_member("_ErrorHolder.__init__", 2, 2),
    ),
    (
        "_ErrorHolder.id",
        native_member("_ErrorHolder.id", 1, 1),
    ),
    (
        "_ErrorHolder.shortDescription",
        native_member("_ErrorHolder.shortDescription", 1, 1),
    ),
    (
        "_ErrorHolder.__repr__",
        native_member("_ErrorHolder.__repr__", 1, 1),
    ),
    (
        "_ErrorHolder.__str__",
        native_member("_ErrorHolder.__str__", 1, 1),
    ),
    (
        "_ErrorHolder.run",
        native_member("_ErrorHolder.run", 2, 2),
    ),
    (
        "_ErrorHolder.__call__",
        native_member("_ErrorHolder.__call__", 2, 2),
    ),
    (
        "TestList.__init__",
        native_member("TestList.__init__", 1, 2),
    ),
    (
        "TestList.__repr__",
        native_member("TestList.__repr__", 1, 1),
    ),
    (
        "TestList.__iter__",
        native_member("TestList.__iter__", 1, 1),
    ),
    (
        "TestList.__len__",
        native_member("TestList.__len__", 1, 1),
    ),
    (
        "TestList.__eq__",
        native_member("TestList.__eq__", 2, 2),
    ),
    (
        "TestList.__add__",
        native_member("TestList.__add__", 2, 2),
    ),
    (
        "_SubTest.__init__",
        native_member("_SubTest.__init__", 3, 3),
    ),
    (
        "_SubTest.__enter__",
        native_member("_SubTest.__enter__", 1, 1),
    ),
    (
        "_SubTest.__exit__",
        native_member("_SubTest.__exit__", 4, 4),
    ),
    (
        "_SubTest.__str__",
        native_member("_SubTest.__str__", 1, 1),
    ),
    ("_SubTest.id", native_member("_SubTest.id", 1, 1)),
    (
        "_SubTest.shortDescription",
        native_member("_SubTest.shortDescription", 1, 1),
    ),
    (
        "_WritelnDecorator.__init__",
        native_member("_WritelnDecorator.__init__", 2, 2),
    ),
    (
        "_WritelnDecorator.__getattr__",
        native_member("_WritelnDecorator.__getattr__", 2, 2),
    ),
    (
        "_WritelnDecorator.writeln",
        native_member("_WritelnDecorator.writeln", 1, 2),
    ),
    (
        "_WritelnDecorator.write",
        native_member("_WritelnDecorator.write", 2, 2),
    ),
    (
        "_AssertRaisesContext.__init__",
        native_member("_AssertRaisesContext.__init__", 3, 4),
    ),
    (
        "_AssertRaisesContext.__enter__",
        native_member("_AssertRaisesContext.__enter__", 1, 1),
    ),
    (
        "_AssertRaisesContext.__exit__",
        native_member("_AssertRaisesContext.__exit__", 4, 4),
    ),
    (
        "sorted_list_difference",
        native_member("sorted_list_difference", 2, 2),
    ),
    (
        "unorderable_list_difference",
        native_member("unorderable_list_difference", 2, 2),
    ),
    (
        "three_way_cmp",
        native_member("three_way_cmp", 2, 2),
    ),
    (
        "_common_shorten_repr",
        native_member("_common_shorten_repr", 2, usize::MAX),
    ),
];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
