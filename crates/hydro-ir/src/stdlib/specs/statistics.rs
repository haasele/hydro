//! `statistics` stdlib module spec.

use super::super::prelude::*;

pub(crate) static STATISTICS_FUNCTIONS: [FunctionSpec; 6] = [
        f("mean", 1, 1, Type::Float),
        f("fmean", 1, 1, Type::Float),
        f("median", 1, 1, Type::Float),
        f("pstdev", 1, 1, Type::Float),
        f("stdev", 1, 1, Type::Float),
        // The C accelerator behind `statistics` exposes the inverse normal
        // CDF that the pure-Python module imports when available.
        f("_normal_dist_inv_cdf", 3, 3, Type::Float),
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
