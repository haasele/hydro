//! `itertools` supplemental call specs.

use hydro_ir::stdlib;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] = &[(
    "chain.from_iterable",
    stdlib::FunctionSpec {
        name: "chain.from_iterable",
        min_args: 1,
        max_args: 1,
        ret: hydro_ir::Type::List,
        params: &["iterable"],
        dynamic_keywords: false,
    },
)];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
