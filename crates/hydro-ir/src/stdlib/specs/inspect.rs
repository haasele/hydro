//! `inspect` stdlib module spec.

use super::super::prelude::*;

/// `inspect`: native introspection over the runtime's function/class/module
/// representations.
///
/// CPython implements most of `inspect` in Python on top of frame, code and
/// traceback objects. Hydro has none of those, so this table declares the
/// native implementation: predicates over runtime values, docstring helpers,
/// `Signature`/`Parameter`/`BoundArguments` construction, and argument
/// binding. See the runtime module for the precise unsupported areas.
///
/// The classes (`Signature`, `Parameter`, `ParameterKind`, `BoundArguments`,
/// `FullArgSpec`, `FrameInfo`) and the `empty` sentinel are declared as
/// constants; the runtime materialises them as real class values so
/// `isinstance` and attribute access behave like CPython.
pub static INSPECT: ModuleSpec = ModuleSpec {
    name: "inspect",
    functions: &[
        // Predicates.
        f("ismodule", 1, 1, Type::Bool),
        f("isclass", 1, 1, Type::Bool),
        f("isfunction", 1, 1, Type::Bool),
        f("ismethod", 1, 1, Type::Bool),
        f("isbuiltin", 1, 1, Type::Bool),
        f("isroutine", 1, 1, Type::Bool),
        f("isgeneratorfunction", 1, 1, Type::Bool),
        // `getgeneratorstate(gen)`: one of the GEN_* labels below.
        f("getgeneratorstate", 1, 1, Type::Str),
        f("iscoroutinefunction", 1, 1, Type::Bool),
        // `inspect.markcoroutinefunction(func)`: tags a callable so
        // `iscoroutinefunction(func)` reports `True` without a code object.
        kw("markcoroutinefunction", 1, 1, Type::Any, &["func"]),
        f("isasyncgenfunction", 1, 1, Type::Bool),
        f("isgenerator", 1, 1, Type::Bool),
        f("iscoroutine", 1, 1, Type::Bool),
        f("isasyncgen", 1, 1, Type::Bool),
        f("isawaitable", 1, 1, Type::Bool),
        f("istraceback", 1, 1, Type::Bool),
        f("ismethodwrapper", 1, 1, Type::Bool),
        f("isframe", 1, 1, Type::Bool),
        f("iscode", 1, 1, Type::Bool),
        f("ismethoddescriptor", 1, 1, Type::Bool),
        f("isdatadescriptor", 1, 1, Type::Bool),
        f("ismemberdescriptor", 1, 1, Type::Bool),
        f("isgetsetdescriptor", 1, 1, Type::Bool),
        f("isabstract", 1, 1, Type::Bool),
        // Docstrings and source provenance.
        f("cleandoc", 1, 1, Type::Str),
        f("getdoc", 1, 1, Type::Any),
        f("getmodule", 1, 1, Type::Any),
        f("getabsfile", 1, 1, Type::Str),
        f("getcomments", 1, 1, Type::Any),
        f("getmro", 1, 1, Type::Tuple),
        // CPython's internal helpers, used by `test.support` to walk a class
        // MRO without invoking the descriptor protocol: the MRO tuple itself
        // and the class namespace mapping.
        f("_static_getmro", 1, 1, Type::Tuple),
        f("_get_dunder_dict_of_class", 1, 1, Type::Dict),
        f("classify_class_attrs", 1, 1, Type::List),
        // `getclasstree(classes, unique=False)`.
        kw("getclasstree", 1, 2, Type::List, &["classes", "unique"]),
        f("getfile", 1, 1, Type::Str),
        f("getsourcefile", 1, 1, Type::Any),
        f("findsource", 1, 1, Type::Tuple),
        f("getsourcelines", 1, 1, Type::Tuple),
        f("getblock", 1, 1, Type::List),
        // `getsource(object)` / `getframeinfo(frame, context=1)`.
        f("getsource", 1, 1, Type::Str),
        kw("getframeinfo", 1, 2, Type::Any, &["frame", "context"]),
        // `get_annotations(obj, *, globals=None, locals=None, eval_str=False,
        // format=Format.VALUE)` (re-exported from `annotationlib`).
        kw_dynamic("get_annotations", 1, 1, Type::Dict, &["obj"]),
        // `getmembers_static(object, predicate=None)`: like `getmembers`, but
        // without triggering the descriptor protocol.
        kw(
            "getmembers_static",
            1,
            2,
            Type::List,
            &["object", "predicate"],
        ),
        kw("unwrap", 1, 2, Type::Any, &["func", "stop"]),
        // Signature construction and argument binding.
        kw(
            "signature",
            1,
            6,
            Type::Any,
            &[
                "obj",
                "follow_wrapped",
                "globals",
                "locals",
                "eval_str",
                "annotation_format",
            ],
        ),
        kw("getfullargspec", 1, 1, Type::Any, &["func"]),
        // `getcallargs(func, /, *positional, **named)`: extra positional
        // arguments and keyword names are the arguments being bound.
        kw_dynamic("getcallargs", 1, usize::MAX, Type::Dict, &["func"]),
        kw("getmembers", 1, 2, Type::List, &["object", "predicate"]),
        kw(
            "getattr_static",
            2,
            3,
            Type::Any,
            &["obj", "attr", "default"],
        ),
        f("currentframe", 0, 0, Type::Any),
        kw("stack", 0, 1, Type::List, &["context"]),
        kw("getclosurevars", 1, 1, Type::Any, &["func"]),
        // `getmodulename(path)`: the module name for a file name, or `None`
        // when the suffix is not an import suffix (`path` may be passed by
        // name, like the Python-level wrapper).
        kw("getmodulename", 1, 1, Type::Any, &["path"]),
    ],
    constants: &[
        // `inspect._sentinel`: the identity sentinel `find_name_in_mro` uses
        // as its "no default supplied" marker, so `default is _sentinel`
        // compares the same object across reads.
        c("_sentinel", Type::Any),
        // Generator state labels returned by `getgeneratorstate`.
        c("GEN_CREATED", Type::Str),
        c("GEN_RUNNING", Type::Str),
        c("GEN_SUSPENDED", Type::Str),
        c("GEN_CLOSED", Type::Str),
        c("empty", Type::Any),
        c("_empty", Type::Any),
        c("Signature", Type::Any),
        c("Parameter", Type::Any),
        c("ParameterKind", Type::Any),
        c("_ParameterKind", Type::Any),
        c("BoundArguments", Type::Any),
        c("FullArgSpec", Type::Any),
        c("FrameInfo", Type::Any),
        c("ClosureVars", Type::Any),
        c("Attribute", Type::Any),
        // `Parameter.kind` members are re-exported by CPython's inspect module
        // for backwards compatibility.
        c("_POSITIONAL_ONLY", Type::Any),
        c("_POSITIONAL_OR_KEYWORD", Type::Any),
        c("_VAR_POSITIONAL", Type::Any),
        c("_KEYWORD_ONLY", Type::Any),
        c("_VAR_KEYWORD", Type::Any),
        // Code-object flag bits, imported by CPython's inspect from `_opcode`.
        c("CO_OPTIMIZED", Type::Int),
        c("CO_NEWLOCALS", Type::Int),
        c("CO_VARARGS", Type::Int),
        c("CO_VARKEYWORDS", Type::Int),
        c("CO_NESTED", Type::Int),
        c("CO_GENERATOR", Type::Int),
        c("CO_NOFREE", Type::Int),
        c("CO_COROUTINE", Type::Int),
        c("CO_ITERABLE_COROUTINE", Type::Int),
        c("CO_ASYNC_GENERATOR", Type::Int),
        c("CO_HAS_DOCSTRING", Type::Int),
        c("CO_METHOD", Type::Int),
    ],
};
