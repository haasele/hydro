//! `_testlimitedcapi` stdlib module spec.

use super::super::prelude::*;

/// `_testlimitedcapi`: the limited-API test helpers this runtime can answer.
///
/// `Modules/_testlimitedcapi/abstract.c` exposes the `PySequence_GetItem`/
/// `PySequence_SetItem`/`PySequence_DelItem` wrappers so the official suite can
/// exercise the raw `sq_item`/`sq_ass_item` slots. Hydro implements them over
/// its native sequences with CPython's raw (non-normalised) index semantics.
pub static _TESTLIMITEDCAPI: ModuleSpec = ModuleSpec {
    name: "_testlimitedcapi",
    functions: &[
        f("sequence_getitem", 2, 2, Type::Any),
        f("sequence_setitem", 3, 3, Type::None),
        f("sequence_delitem", 2, 2, Type::None),
        // `test.support.built_with_c_assertions()`: Hydro release builds do not
        // compile C assertions, so the answer is 0.
        f("_py_getbuiltwithassert", 0, 0, Type::Int),
    ],
    constants: &[],
};
