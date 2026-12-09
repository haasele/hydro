//! `collections_abc` stdlib module spec.

use super::super::prelude::*;

/// `collections.abc`: the same class objects as [`_COLLECTIONS_ABC`].
///
/// The extra `abc` constant is a frontend workaround: `import collections.abc`
/// binds `collections` to this spec, and the nested-module chain resolver only
/// knows `os.path`, so `collections.abc.Mapping` reaches the runtime as
/// `collections.abc` followed by a dynamic attribute. The constant resolves
/// that intermediate expression to this module's value.
pub static COLLECTIONS_ABC: ModuleSpec = ModuleSpec {
    name: "collections.abc",
    functions: &[],
    constants: &[
        c("abc", Type::Any),
        c("Buffer", Type::Any),
        c("Awaitable", Type::Any),
        c("AsyncIterable", Type::Any),
        c("AsyncIterator", Type::Any),
        c("AsyncGenerator", Type::Any),
        c("Hashable", Type::Any),
        c("Iterable", Type::Any),
        c("Iterator", Type::Any),
        c("Generator", Type::Any),
        c("Reversible", Type::Any),
        c("Sized", Type::Any),
        c("Container", Type::Any),
        c("Callable", Type::Any),
        c("Collection", Type::Any),
        c("ByteString", Type::Any),
        c("Set", Type::Any),
        c("MutableSet", Type::Any),
        c("Mapping", Type::Any),
        c("MutableMapping", Type::Any),
        c("Sequence", Type::Any),
        c("MutableSequence", Type::Any),
        c("MappingView", Type::Any),
        c("KeysView", Type::Any),
        c("ItemsView", Type::Any),
        c("ValuesView", Type::Any),
        c("Coroutine", Type::Any),
    ],
};
