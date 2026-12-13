//! `dataclasses` stdlib module spec.

use super::super::prelude::*;

/// `dataclasses`: the decorator is expanded by the frontend, which reads a
/// field's `field(...)` call from the class-body AST. The names still need a
/// runtime value: `dataclass` is inert, `field` returns a real `Field`
/// instance so executing the class body succeeds, and `MISSING` is the shared
/// sentinel the omitted field settings carry.
///
/// `replace(obj, **changes)` takes its single positional argument plus
/// arbitrary keyword names, so it forwards every keyword to the runtime
/// ([`kw_dynamic`]); the runtime shallow-copies the instance attributes.
/// `fields(class_or_instance)` returns the declared `Field` objects as a
/// tuple, and `asdict(obj, *, dict_factory=dict)` walks those fields to build
/// the nested mapping.
pub static DATACLASSES: ModuleSpec = ModuleSpec {
    name: "dataclasses",
    functions: &[
        // `field(*, default=MISSING, default_factory=MISSING, init=True, ...)`:
        // CPython takes no positional arguments; all names are keyword-only,
        // so the generic binder must not shift `default_factory` into a
        // `default` slot.
        kw_dynamic("field", 0, 0, Type::Any, &[]),
        kw_dynamic("replace", 1, 1, Type::Any, &["obj"]),
        // `asdict(obj, *, dict_factory=dict)`: recursively converts a dataclass
        // instance to a mapping; `dict_factory` is keyword-only, so keywords
        // are forwarded to the runtime.
        kw_dynamic("asdict", 1, 1, Type::Dict, &["obj"]),
        // `astuple(obj)`: the same recursive walk, producing tuples.
        kw_dynamic("astuple", 1, 1, Type::Tuple, &["obj"]),
        // `is_dataclass(obj)`: true for a dataclass or one of its instances.
        f("is_dataclass", 1, 1, Type::Bool),
        // `fields(class_or_instance)`: tuple of the declared `Field` objects.
        f("fields", 1, 1, Type::Tuple),
        // `make_dataclass(cls_name, fields, *, bases=(), namespace=None, ...)`:
        // builds and returns a new dataclass. The keyword-only options follow
        // `dataclass()`.
        kw(
            "make_dataclass",
            2,
            17,
            Type::Any,
            &[
                "cls_name",
                "fields",
                "bases",
                "namespace",
                "init",
                "repr",
                "eq",
                "order",
                "unsafe_hash",
                "frozen",
                "match_args",
                "kw_only",
                "slots",
                "weakref_slot",
                "module",
                "decorator",
            ],
        ),
    ],
    constants: &[
        c("dataclass", Type::Any),
        c("InitVar", Type::Any),
        // `Field`: the descriptor `field()` builds.
        c("Field", Type::Any),
        // `MISSING`: the sentinel omitted `field()` settings carry.
        c("MISSING", Type::Any),
        // `KW_ONLY`: the pseudo-field annotation that marks the following
        // dataclass fields keyword-only.
        c("KW_ONLY", Type::Any),
        c("_HAS_DEFAULT_FACTORY", Type::Any),
        // `FrozenInstanceError`: the exception a frozen dataclass write raises.
        c("FrozenInstanceError", Type::Any),
    ],
};
