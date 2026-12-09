//! `statistics` stdlib module spec.

use super::super::prelude::*;

pub(crate) static STATISTICS_FUNCTIONS: [FunctionSpec; 5] = [
        f("mean", 1, 1, Type::Float),
        f("fmean", 1, 1, Type::Float),
        f("median", 1, 1, Type::Float),
        f("pstdev", 1, 1, Type::Float),
        f("stdev", 1, 1, Type::Float),
];

pub(crate) static STATISTICS_CONSTANTS: [ConstantSpec; 1] = [
        // `statistics.StatisticsError`: the `ValueError` subclass raised for
        // empty or otherwise invalid samples.
        c("StatisticsError", Type::Any),
];

pub static STATISTICS: ModuleSpec = ModuleSpec {
    name: "statistics",
    functions: &STATISTICS_FUNCTIONS,
    constants: &STATISTICS_CONSTANTS,
};
