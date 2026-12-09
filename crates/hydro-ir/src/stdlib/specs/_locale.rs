//! `_locale` stdlib module spec.

use super::super::prelude::*;

use super::locale::LOCALE;

/// `_locale`: the C accelerator behind `locale`.
pub static _LOCALE: ModuleSpec = ModuleSpec {
    name: "_locale",
    functions: LOCALE.functions,
    constants: LOCALE.constants,
};
