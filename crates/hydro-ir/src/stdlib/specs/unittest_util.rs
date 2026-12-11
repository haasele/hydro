//! `unittest.util` stdlib module spec.

use super::super::prelude::*;

/// `unittest.util`: helpers used by `TestCase` and the CPython test runner.
pub static UNITTEST_UTIL: ModuleSpec = ModuleSpec {
    name: "unittest.util",
    functions: &[
        f("strclass", 1, 1, Type::Str),
        f("safe_repr", 1, 2, Type::Str),
        f("sorted_list_difference", 2, 2, Type::Tuple),
        f("unorderable_list_difference", 2, 2, Type::Tuple),
        f("three_way_cmp", 2, 2, Type::Int),
        // The `assertCountEqual` helpers `unittest.case` imports by name.
        f("_count_diff_all_purpose", 2, 2, Type::List),
        f("_count_diff_hashable", 2, 2, Type::List),
        f("_common_shorten_repr", 0, usize::MAX, Type::Tuple),
    ],
    // The two test-like container classes are real class values.
    constants: &[c("_ErrorHolder", Type::Any), c("TestList", Type::Any)],
};

