//! `operator` stdlib module spec.

use super::super::prelude::*;

pub static OPERATOR: ModuleSpec = ModuleSpec {
    name: "operator",
    functions: &OPERATOR_FUNCTIONS,
    constants: &[
        // The public function names, mirroring `Lib/test/test_operator.py`'s
        // computation from `vars(operator)`: every non-dunder function this
        // module serves, including `_compare_digest`, `aiter` and `next`.
        c("__all__", Type::List),
    ],
};
