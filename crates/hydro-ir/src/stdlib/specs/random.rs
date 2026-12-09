//! `random` stdlib module spec.

use super::super::prelude::*;

pub(crate) static RANDOM_FUNCTIONS: [FunctionSpec; 16] = [
        f("seed", 0, 1, Type::None),
        f("random", 0, 0, Type::Float),
        f("randint", 2, 2, Type::Int),
        f("randrange", 1, 3, Type::Int),
        f("choice", 1, 1, Type::Any),
        f("uniform", 2, 2, Type::Float),
        // `gauss(mu=0.0, sigma=1.0)`/`normalvariate(mu=0.0, sigma=1.0)`: draws
        // from a normal distribution using the module generator.
        kw("gauss", 0, 2, Type::Float, &["mu", "sigma"]),
        kw("normalvariate", 0, 2, Type::Float, &["mu", "sigma"]),
        // `expovariate(lambd=1.0)`: an exponential draw; the parameter is
        // named `lambd` because `lambda` is reserved.
        kw("expovariate", 0, 1, Type::Float, &["lambd"]),
        f("shuffle", 1, 1, Type::None),
        // `random.sample(population, k)`: `k` distinct elements as a list.
        f("sample", 2, 2, Type::List),
        // `choices(population, weights=None, *, cum_weights=None, k=1)`: `k`
        // draws with replacement. `cum_weights` and `k` are keyword-only, so
        // only their names are declared and the runtime reads them from the
        // keyword payload.
        kw_dynamic("choices", 1, 2, Type::List, &["population", "weights"]),
        // `randbytes(n)`: `n` random bytes.
        f("randbytes", 1, 1, Type::Bytes),
        // `getrandbits(k)`: a non-negative random int with `k` bits drawn from
        // the global SplitMix64 generator.
        f("getrandbits", 1, 1, Type::Int),
        kw("Random", 0, 1, Type::Any, &["seed"]),
        // `random.SystemRandom(seed=None)`: every draw comes from the OS
        // entropy source; the optional seed is ignored.
        kw("SystemRandom", 0, 1, Type::Any, &["seed"]),
];

pub(crate) static RANDOM_CONSTANTS: [ConstantSpec; 0] = [];

pub static RANDOM: ModuleSpec = ModuleSpec {
    name: "random",
    functions: &RANDOM_FUNCTIONS,
    constants: &RANDOM_CONSTANTS,
};
