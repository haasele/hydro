//! Function/arity table for the `types` constructors the central spec does not
//! model.

use super::*;

/// One argument, positional-only: the shape of every internal `types` helper.
const fn internal(name: &'static str) -> (&'static str, stdlib::FunctionSpec) {
    (
        name,
        stdlib::FunctionSpec {
            name,
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    )
}

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "CellType",
        stdlib::FunctionSpec {
            name: "CellType",
            min_args: 0,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    // `types.BuiltinFunctionType`/`BuiltinMethodType`/`MethodDescriptorType`
    // and the other descriptor type names are native predicate functions the
    // `isinstance` dispatcher recognises; declaring one argument keeps a
    // direct call an ordinary arity error.
    internal("BuiltinFunctionType"),
    internal("BuiltinMethodType"),
    internal("ClassMethodDescriptorType"),
    internal("MethodDescriptorType"),
    internal("MethodWrapperType"),
    internal("WrapperDescriptorType"),
    // `_GeneratorWrapper` introspection properties delegate to the wrapped
    // generator object.
    internal("_generator_wrapper_get_gi_code"),
    internal("_generator_wrapper_get_gi_frame"),
    internal("_generator_wrapper_get_gi_running"),
    internal("_generator_wrapper_get_gi_suspended"),
    internal("_generator_wrapper_get_gi_yieldfrom"),
    internal("_generator_wrapper_get_cr_code"),
    internal("_generator_wrapper_get_cr_frame"),
    internal("_generator_wrapper_get_cr_running"),
    internal("_generator_wrapper_get_cr_suspended"),
    internal("_generator_wrapper_get_cr_await"),
    // `SimpleNamespace`'s slot methods: bound calls use the full-entry
    // trampoline, but an unbound read off the class calls them positionally
    // through the module dispatcher.
    (
        "_simple_namespace_repr",
        stdlib::FunctionSpec {
            name: "_simple_namespace_repr",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "_simple_namespace_eq",
        stdlib::FunctionSpec {
            name: "_simple_namespace_eq",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "_simple_namespace_ne",
        stdlib::FunctionSpec {
            name: "_simple_namespace_ne",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "_simple_namespace_replace",
        stdlib::FunctionSpec {
            name: "_simple_namespace_replace",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "SimpleNamespace.__init__",
        stdlib::FunctionSpec {
            name: "SimpleNamespace.__init__",
            min_args: 1,
            max_args: usize::MAX,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        // `types.MethodType(function, instance)`: the bound-method
        // constructor. Both parameters are positional-only, like CPython's
        // `method` type, so no keyword names are declared.
        "MethodType",
        stdlib::FunctionSpec {
            name: "MethodType",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "ModuleType.__init__",
        stdlib::FunctionSpec {
            name: "ModuleType.__init__",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::None,
            params: &["self", "name", "doc"],
            dynamic_keywords: false,
        },
    ),
    // Native members of the `method` class (`types.MethodType`).
    (
        "MethodType.__init__",
        stdlib::FunctionSpec {
            name: "MethodType.__init__",
            min_args: 3,
            max_args: 3,
            ret: hydro_ir::Type::None,
            params: &["self", "function", "instance"],
            dynamic_keywords: false,
        },
    ),
    (
        "MethodType.__call__",
        stdlib::FunctionSpec {
            name: "MethodType.__call__",
            min_args: 1,
            max_args: usize::MAX,
            ret: hydro_ir::Type::Any,
            params: &["self"],
            dynamic_keywords: false,
        },
    ),
    // Native members of the traceback class (`exc::traceback_class`).
    (
        "TracebackType.__init__",
        stdlib::FunctionSpec {
            name: "TracebackType.__init__",
            min_args: 5,
            max_args: 5,
            ret: hydro_ir::Type::None,
            params: &["self", "tb_next", "tb_frame", "tb_lasti", "tb_lineno"],
            dynamic_keywords: false,
        },
    ),
    (
        "TracebackType.__setattr__",
        stdlib::FunctionSpec {
            name: "TracebackType.__setattr__",
            min_args: 3,
            max_args: 3,
            ret: hydro_ir::Type::None,
            params: &["self", "name", "value"],
            dynamic_keywords: false,
        },
    ),
    (
        "TracebackType.__delattr__",
        stdlib::FunctionSpec {
            name: "TracebackType.__delattr__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &["self", "name"],
            dynamic_keywords: false,
        },
    ),
    (
        "TracebackType.__eq__",
        stdlib::FunctionSpec {
            name: "TracebackType.__eq__",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &["self", "other"],
            dynamic_keywords: false,
        },
    ),
    // `types.MappingProxyType`'s read-only mapping surface.
    (
        "mappingproxy.__getitem__",
        mappingproxy_spec("mappingproxy.__getitem__", 2, 2, hydro_ir::Type::Any, &["self", "key"]),
    ),
    (
        "mappingproxy.__setitem__",
        mappingproxy_spec("mappingproxy.__setitem__", 3, 3, hydro_ir::Type::None, &["self", "key", "value"]),
    ),
    (
        "mappingproxy.__delitem__",
        mappingproxy_spec("mappingproxy.__delitem__", 2, 2, hydro_ir::Type::None, &["self", "key"]),
    ),
    (
        "mappingproxy.__contains__",
        mappingproxy_spec("mappingproxy.__contains__", 2, 2, hydro_ir::Type::Bool, &["self", "key"]),
    ),
    (
        "mappingproxy.__iter__",
        mappingproxy_spec("mappingproxy.__iter__", 1, 1, hydro_ir::Type::Any, &["self"]),
    ),
    (
        "mappingproxy.__len__",
        mappingproxy_spec("mappingproxy.__len__", 1, 1, hydro_ir::Type::Int, &["self"]),
    ),
    (
        "mappingproxy.__eq__",
        mappingproxy_spec("mappingproxy.__eq__", 2, 2, hydro_ir::Type::Bool, &["self", "other"]),
    ),
    (
        "mappingproxy.__repr__",
        mappingproxy_spec("mappingproxy.__repr__", 1, 1, hydro_ir::Type::Str, &["self"]),
    ),
    (
        "mappingproxy.get",
        mappingproxy_spec("mappingproxy.get", 2, 3, hydro_ir::Type::Any, &["self", "key", "default"]),
    ),
    (
        "mappingproxy.keys",
        mappingproxy_spec("mappingproxy.keys", 1, 1, hydro_ir::Type::List, &["self"]),
    ),
    (
        "mappingproxy.values",
        mappingproxy_spec("mappingproxy.values", 1, 1, hydro_ir::Type::List, &["self"]),
    ),
    (
        "mappingproxy.items",
        mappingproxy_spec("mappingproxy.items", 1, 1, hydro_ir::Type::List, &["self"]),
    ),
    (
        "mappingproxy.copy",
        mappingproxy_spec("mappingproxy.copy", 1, 1, hydro_ir::Type::Dict, &["self"]),
    ),
];

const fn mappingproxy_spec(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    ret: hydro_ir::Type,
    params: &'static [&'static str],
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret,
        params,
        dynamic_keywords: false,
    }
}

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
