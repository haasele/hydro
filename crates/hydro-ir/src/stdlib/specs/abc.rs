//! `abc` stdlib module spec.

use super::super::prelude::*;

/// `abc`: abstract base classes (PEP 3119).
///
/// `ABCMeta` is a real metaclass class (a subclass of the native `type` class)
/// with `register`, `__instancecheck__`, `__subclasscheck__` and
/// `__abstractmethods__`; `ABC` is the mix-in helper whose metaclass is
/// `ABCMeta`. Virtual-subclass registrations are consulted by the runtime
/// `isinstance`/`issubclass` paths. The deprecated decorator classes are
/// importable but raise a tagged `NotImplementedError` when called (use
/// `@classmethod`/`@staticmethod`/`@property` with `@abstractmethod`).
pub(crate) static ABC_FUNCTIONS: [FunctionSpec; 6] = [
        f("abstractmethod", 1, 1, Type::Any),
        f("get_cache_token", 0, 0, Type::Int),
        f("update_abstractmethods", 1, 1, Type::Any),
        f("abstractclassmethod", 1, 1, Type::Any),
        f("abstractstaticmethod", 1, 1, Type::Any),
        f("abstractproperty", 1, 1, Type::Any),
];

pub(crate) static ABC_CONSTANTS: [ConstantSpec; 2] = [c("ABC", Type::Any), c("ABCMeta", Type::Any)];

pub static ABC: ModuleSpec = ModuleSpec {
    name: "abc",
    functions: &ABC_FUNCTIONS,
    constants: &ABC_CONSTANTS,
};
