//! `_csv` stdlib module spec.

use super::super::prelude::*;
use super::csv::CSV;

/// `_csv`: the C accelerator behind `csv`.
pub static _CSV: ModuleSpec = ModuleSpec {
    name: "_csv",
    functions: CSV.functions,
    constants: CSV.constants,
};
