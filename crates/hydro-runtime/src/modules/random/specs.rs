//! Supplemental `FunctionSpec` table for the `random` proxy class methods.
//!
//! The central spec cannot express the `Random`/`SystemRandom` proxy surface,
//! so these entries are looked up through the directory's `function_spec` hook.

use super::*;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "Random.__call__",
        stdlib::FunctionSpec {
            name: "Random.__call__",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &["self", "seed"],
            dynamic_keywords: true,
        },
    ),
    (
        "Random.getrandbits",
        native_member("Random.getrandbits", 2, 2),
    ),
    ("Random.random", native_member("Random.random", 1, 1)),
    ("Random.seed", native_member("Random.seed", 1, 2)),
    (
        "Random.randint",
        native_member("Random.randint", 3, 3),
    ),
    (
        "Random.randrange",
        native_member("Random.randrange", 2, 4),
    ),
    ("Random.choice", native_member("Random.choice", 2, 2)),
    (
        "Random.uniform",
        native_member("Random.uniform", 3, 3),
    ),
    (
        "Random.gauss",
        native_dynamic_member("Random.gauss", 1, 3, &["self", "mu", "sigma"]),
    ),
    (
        "Random.normalvariate",
        native_dynamic_member("Random.normalvariate", 1, 3, &["self", "mu", "sigma"]),
    ),
    (
        "Random.shuffle",
        native_member("Random.shuffle", 2, 2),
    ),
    ("Random.sample", native_member("Random.sample", 3, 3)),
    // `choices(population, weights=None, *, ...)` reaches the wrapper with the
    // receiver plus the two positional slots.
    (
        "Random.choices",
        native_member("Random.choices", 2, 3),
    ),
    (
        "Random.randbytes",
        native_member("Random.randbytes", 2, 2),
    ),
    // The `random.SystemRandom` proxy carries the same method surface, bound
    // to the OS-backed generator (`secrets` reads these off the instance).
    (
        "SystemRandom.__call__",
        stdlib::FunctionSpec {
            name: "SystemRandom.__call__",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &["self", "seed"],
            dynamic_keywords: true,
        },
    ),
    (
        "SystemRandom.getrandbits",
        native_member("SystemRandom.getrandbits", 2, 2),
    ),
    (
        "SystemRandom.random",
        native_member("SystemRandom.random", 1, 1),
    ),
    (
        "SystemRandom.seed",
        native_member("SystemRandom.seed", 1, 2),
    ),
    (
        "SystemRandom.randint",
        native_member("SystemRandom.randint", 3, 3),
    ),
    (
        "SystemRandom.randrange",
        native_member("SystemRandom.randrange", 2, 4),
    ),
    (
        "SystemRandom.choice",
        native_member("SystemRandom.choice", 2, 2),
    ),
    (
        "SystemRandom.uniform",
        native_member("SystemRandom.uniform", 3, 3),
    ),
    (
        "SystemRandom.gauss",
        native_dynamic_member("SystemRandom.gauss", 1, 3, &["self", "mu", "sigma"]),
    ),
    (
        "SystemRandom.normalvariate",
        native_dynamic_member("SystemRandom.normalvariate", 1, 3, &["self", "mu", "sigma"]),
    ),
    (
        "SystemRandom.shuffle",
        native_member("SystemRandom.shuffle", 2, 2),
    ),
    (
        "SystemRandom.sample",
        native_member("SystemRandom.sample", 3, 3),
    ),
    (
        "SystemRandom._randbelow",
        native_member("SystemRandom._randbelow", 2, 2),
    ),
    (
        "SystemRandom.randbytes",
        native_member("SystemRandom.randbytes", 2, 2),
    ),
    (
        "SystemRandom.choices",
        native_member("SystemRandom.choices", 2, 3),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
