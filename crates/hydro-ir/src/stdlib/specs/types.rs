//! `types` stdlib module spec.

use super::super::prelude::*;

/// `types`: annotation/`isinstance` placeholders and `SimpleNamespace`.
///
/// `SimpleNamespace` takes one optional mapping; native module calls have no
/// `**kwargs` lowering yet, so the mapping is the runtime spelling of
/// CPython's keyword constructor.
pub(crate) static TYPES_FUNCTIONS: [FunctionSpec; 9] = [
        kw_dynamic("SimpleNamespace", 0, usize::MAX, Type::Any, &[]),
        // `new_class(name, bases=(), kwds=None, exec_body=None)`: the
        // functional class factory; every trailing argument is optional and
        // `kwds`/`exec_body` keep their keyword spellings.
        kw_dynamic("new_class", 0, 4, Type::Any, &[]),
        // `FunctionType(code, globals, name=None, argdefs=None, closure=None,
        // kwdefaults=None)` builds a callable from code metadata. Declared as
        // a function so calls lower as a module call; the runtime still
        // exposes the class value through `constant` for identity checks.
        kw(
            "FunctionType",
            1,
            6,
            Type::Any,
            &[
                "code",
                "globals",
                "name",
                "argdefs",
                "closure",
                "kwdefaults",
            ],
        ),
        // `DynamicClassAttribute(fget=None, fset=None, fdel=None, doc=None)`:
        // a real data descriptor at runtime (`module_get` returns the cached
        // class, so `isinstance(v, types.DynamicClassAttribute)` holds).
        kw_dynamic(
            "DynamicClassAttribute",
            0,
            4,
            Type::Any,
            &["fget", "fset", "fdel", "doc"],
        ),
        // `get_original_bases(cls, /)`: the class's `__orig_bases__` when
        // present, else its real bases (Hydro records the declared bases, so
        // generic aliases stay visible).
        f("get_original_bases", 1, 1, Type::Tuple),
        kw(
            "prepare_class",
            2,
            3,
            Type::Tuple,
            &["name", "bases", "kwds"],
        ),
        f("resolve_bases", 1, 1, Type::Any),
        // `coroutine(func)`: the decorator that marks a generator function as
        // an iterable coroutine. Hydro has no code objects, so the equivalent
        // is the runtime's coroutine-function marker; a callable that cannot
        // carry it is returned unchanged.
        kw("coroutine", 1, 1, Type::Any, &["func"]),
        // `MappingProxyType(mapping)`: the read-only wrapper constructor.
        f("MappingProxyType", 1, 1, Type::Any),
];

pub(crate) static TYPES_CONSTANTS: [ConstantSpec; 25] = [
        c("CodeType", Type::Any),
        // CPython removed `ClassType` in 3 but the `six` compatibility layer
        // still references it in a version-guarded branch; keep the alias so
        // the reference resolves.
        c("ClassType", Type::Any),
        c("FrameType", Type::Any),
        c("UnionType", Type::Any),
        c("BuiltinFunctionType", Type::Any),
        c("BuiltinMethodType", Type::Any),
        c("LambdaType", Type::Any),
        c("MethodType", Type::Any),
        c("GeneratorType", Type::Any),
        c("CoroutineType", Type::Any),
        // The adaptor `types.coroutine` returns around a generator-like
        // call result (`test_asyncio/test_pep492` inspects it).
        c("_GeneratorWrapper", Type::Any),
        c("AsyncGeneratorType", Type::Any),
        c("EllipsisType", Type::Any),
        c("NotImplementedType", Type::Any),
        c("MethodWrapperType", Type::Any),
        c("WrapperDescriptorType", Type::Any),
        c("MethodDescriptorType", Type::Any),
        c("ClassMethodDescriptorType", Type::Any),
        c("GetSetDescriptorType", Type::Any),
        c("MemberDescriptorType", Type::Any),
        c("GenericAlias", Type::Any),
        c("MappingProxyType", Type::Any),
        c("ModuleType", Type::Any),
        c("NoneType", Type::Any),
        c("TracebackType", Type::Any),
];

pub static TYPES: ModuleSpec = ModuleSpec {
    name: "types",
    functions: &TYPES_FUNCTIONS,
    constants: &TYPES_CONSTANTS,
};

