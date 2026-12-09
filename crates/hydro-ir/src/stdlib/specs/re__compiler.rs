//! `re._compiler` stdlib module spec.

use super::super::prelude::*;

/// `re._compiler`: the pattern compiler facade. `compile` is the engine
/// `re.compile` exposes and `isstring` the pattern-type predicate; the SRE
/// parse-tree builders are not provided.
pub static RE_COMPILER: ModuleSpec = ModuleSpec {
    name: "re._compiler",
    functions: &[
        f("compile", 1, 2, Type::Any),
        f("isstring", 1, 1, Type::Bool),
        // `_generate_overlap_table(prefix)`.
        f("_generate_overlap_table", 1, 1, Type::List),
    ],
    constants: &RE_CONSTANTS,
};
