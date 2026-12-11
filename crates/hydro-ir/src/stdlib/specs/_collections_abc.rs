//! `_collections_abc` stdlib module spec.

use super::super::prelude::*;

/// `_collections_abc`: the abstract base class objects. The pure-Python
/// `collections.abc` module imports every name from here.
pub static _COLLECTIONS_ABC: ModuleSpec = ModuleSpec {
    name: "_collections_abc",
    // Native bodies of the `register` method installed on every ABC class and
    // of `Buffer`'s `__buffer__`/`__subclasshook__`. The names are
    // underscore-hidden from `import *`; `register` raises
    // `NotImplementedError` because virtual subclass registration is not
    // emulated, and `Buffer`'s methods implement PEP 688.
    functions: &[
        f("_abc_register", 1, 1, Type::None),
        f("_abc_buffer", 2, 2, Type::Any),
        f("_abc_buffer_subclasshook", 2, 2, Type::Bool),
        f("_abc_collections_subclasshook", 2, 2, Type::Any),
    ],
    constants: &[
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
