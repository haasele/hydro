//! `memcached` stdlib module spec.

use super::super::prelude::*;

/// `memcached`: native ASCII protocol client used by the benchmark app.
///
/// A connection is a capsule; `set` returns `True` after a `STORED` reply and
/// reconnects lazily after I/O or protocol failure.
pub static MEMCACHED: ModuleSpec = ModuleSpec {
    name: "memcached",
    functions: &[f("connect", 2, 2, Type::Any), f("set", 4, 4, Type::Bool)],
    constants: &[],
};
