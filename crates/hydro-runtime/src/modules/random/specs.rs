//! Supplemental `FunctionSpec` table for the `random` surface.
//!
//! The central spec predates the Python-level `Random` class. Hydro implements
//! that class natively, so the methods of `Random`/`SystemRandom` and the
//! distribution helpers that only the class defines live here. The shared
//! dispatcher consults this table before the central spec, which also gives
//! the module-level functions their Python parameter names (needed for
//! keyword calls such as `randrange(10, step=2)` and `sample(pop, k=3)`).

use super::*;

/// A named-parameter spec without extra keyword passthrough.
const fn named(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    params: &'static [&'static str],
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords: false,
    }
}

/// A named-parameter spec that also forwards keyword-only names to the
/// module's keyword dispatcher (`choices`' `cum_weights`/`k`, `sample`'s
/// `counts`).
const fn dynamic(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    params: &'static [&'static str],
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords: true,
    }
}

/// `random.Random.<method>` spec.
macro_rules! method {
    ($name:literal, $min:expr, $max:expr, [$($param:literal),*]) => {
        (
            concat!("Random.", $name),
            named(concat!("Random.", $name), $min, $max, &[$($param),*]),
        )
    };
}

/// `random.SystemRandom.<method>` spec.
macro_rules! system_method {
    ($name:literal, $min:expr, $max:expr, [$($param:literal),*]) => {
        (
            concat!("SystemRandom.", $name),
            named(concat!("SystemRandom.", $name), $min, $max, &[$($param),*]),
        )
    };
}

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    // Module-level overrides/extras. `seed` gains `version`; the integer
    // helpers gain their Python parameter names so keyword calls bind.
    ("seed", named("seed", 0, 2, &["a", "version"])),
    ("randrange", named("randrange", 1, 3, &["start", "stop", "step"])),
    ("randint", named("randint", 2, 2, &["a", "b"])),
    ("sample", dynamic("sample", 2, 2, &["population", "k"])),
    ("getstate", named("getstate", 0, 0, &[])),
    ("setstate", named("setstate", 1, 1, &["state"])),
    ("triangular", named("triangular", 0, 3, &["low", "high", "mode"])),
    (
        "lognormvariate",
        named("lognormvariate", 2, 2, &["mu", "sigma"]),
    ),
    ("expovariate", named("expovariate", 0, 1, &["lambd"])),
    (
        "vonmisesvariate",
        named("vonmisesvariate", 2, 2, &["mu", "kappa"]),
    ),
    ("gammavariate", named("gammavariate", 2, 2, &["alpha", "beta"])),
    ("betavariate", named("betavariate", 2, 2, &["alpha", "beta"])),
    ("paretovariate", named("paretovariate", 1, 1, &["alpha"])),
    (
        "weibullvariate",
        named("weibullvariate", 2, 2, &["alpha", "beta"]),
    ),
    ("binomialvariate", named("binomialvariate", 0, 2, &["n", "p"])),
    ("main", named("main", 0, 1, &["arg_list"])),
    ("_parse_args", named("_parse_args", 1, 1, &["arg_list"])),
    method!("__call__", 1, 2, ["self", "seed"]),
    method!("getrandbits", 2, 2, ["self", "k"]),
    method!("getstate", 1, 1, ["self"]),
    method!("setstate", 2, 2, ["self", "state"]),
    method!("random", 1, 1, ["self"]),
    method!("seed", 1, 3, ["self", "a", "version"]),
    method!("randint", 3, 3, ["self", "a", "b"]),
    method!("randrange", 2, 4, ["self", "start", "stop", "step"]),
    method!("choice", 2, 2, ["self", "seq"]),
    method!("uniform", 3, 3, ["self", "a", "b"]),
    method!("gauss", 1, 3, ["self", "mu", "sigma"]),
    method!("normalvariate", 1, 3, ["self", "mu", "sigma"]),
    method!("triangular", 1, 4, ["self", "low", "high", "mode"]),
    method!("lognormvariate", 3, 3, ["self", "mu", "sigma"]),
    method!("expovariate", 1, 2, ["self", "lambd"]),
    method!("vonmisesvariate", 3, 3, ["self", "mu", "kappa"]),
    method!("gammavariate", 3, 3, ["self", "alpha", "beta"]),
    method!("betavariate", 3, 3, ["self", "alpha", "beta"]),
    method!("paretovariate", 2, 2, ["self", "alpha"]),
    method!("weibullvariate", 3, 3, ["self", "alpha", "beta"]),
    method!("binomialvariate", 1, 3, ["self", "n", "p"]),
    method!("shuffle", 2, 2, ["self", "x"]),
    (
        "Random.sample",
        dynamic("Random.sample", 3, 3, &["self", "population", "k"]),
    ),
    (
        "Random.choices",
        dynamic("Random.choices", 2, 3, &["self", "population", "weights"]),
    ),
    method!("randbytes", 2, 2, ["self", "n"]),
    method!("_randbelow", 2, 2, ["self", "n"]),
    system_method!("__call__", 1, 2, ["self", "seed"]),
    system_method!("getrandbits", 2, 2, ["self", "k"]),
    system_method!("getstate", 1, 1, ["self"]),
    system_method!("setstate", 2, 2, ["self", "state"]),
    system_method!("random", 1, 1, ["self"]),
    system_method!("seed", 1, 3, ["self", "a", "version"]),
    system_method!("randint", 3, 3, ["self", "a", "b"]),
    system_method!("randrange", 2, 4, ["self", "start", "stop", "step"]),
    system_method!("choice", 2, 2, ["self", "seq"]),
    system_method!("uniform", 3, 3, ["self", "a", "b"]),
    system_method!("gauss", 1, 3, ["self", "mu", "sigma"]),
    system_method!("normalvariate", 1, 3, ["self", "mu", "sigma"]),
    system_method!("triangular", 1, 4, ["self", "low", "high", "mode"]),
    system_method!("lognormvariate", 3, 3, ["self", "mu", "sigma"]),
    system_method!("expovariate", 1, 2, ["self", "lambd"]),
    system_method!("vonmisesvariate", 3, 3, ["self", "mu", "kappa"]),
    system_method!("gammavariate", 3, 3, ["self", "alpha", "beta"]),
    system_method!("betavariate", 3, 3, ["self", "alpha", "beta"]),
    system_method!("paretovariate", 2, 2, ["self", "alpha"]),
    system_method!("weibullvariate", 3, 3, ["self", "alpha", "beta"]),
    system_method!("binomialvariate", 1, 3, ["self", "n", "p"]),
    system_method!("shuffle", 2, 2, ["self", "x"]),
    (
        "SystemRandom.sample",
        dynamic("SystemRandom.sample", 3, 3, &["self", "population", "k"]),
    ),
    (
        "SystemRandom.choices",
        dynamic("SystemRandom.choices", 2, 3, &["self", "population", "weights"]),
    ),
    system_method!("randbytes", 2, 2, ["self", "n"]),
    system_method!("_randbelow", 2, 2, ["self", "n"]),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
