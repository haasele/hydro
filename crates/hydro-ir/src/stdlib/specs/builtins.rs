//! `builtins` stdlib module spec.

use super::super::prelude::*;

/// `builtins`: the module namespace mirroring interpreter builtins.
///
/// The table covers every name the compiler resolves through
/// `hydro_ir::Builtin::from_name` plus the attribute-only entries
/// (`setattr`, `object`, ...). Runtime dispatch for these functions and
/// constants belongs to the builtins module implementation; this spec makes
/// the names importable and gives native function values their arity.
pub static BUILTINS: ModuleSpec = ModuleSpec {
    name: "builtins",
    functions: &[
        // Names the compiler also makes available unqualified.
        f("print", 0, usize::MAX, Type::None),
        f("len", 1, 1, Type::Int),
        f("str", 0, 3, Type::Str),
        f("repr", 1, 1, Type::Str),
        f("ascii", 1, 1, Type::Str),
        f("hash", 1, 1, Type::Int),
        // `int(x=0, base=10)`: `base` is keyword-bindable (CPython rejects a
        // keyword `x`, but the slot binder cannot express that split).
        kw("int", 0, 2, Type::Int, &["x", "base"]),
        f("float", 0, 1, Type::Float),
        f("abs", 1, 1, Type::Any),
        f("bool", 0, 1, Type::Bool),
        // `type(x)` reports an object's type; `type(name, bases, ns, **kwds)`
        // creates a class and forwards the extra names to the metaclass
        // resolved from the bases, so they are not declared parameters.
        kw_dynamic("type", 1, 3, Type::Any, &[]),
        f("super", 0, 2, Type::Any),
        f("reversed", 1, 1, Type::Any),
        // CPython 3.14 names every parameter of `__import__`, so callers may
        // pass `globals`, `locals`, `fromlist` and `level` by keyword.
        kw(
            "__import__",
            1,
            5,
            Type::Any,
            &["name", "globals", "locals", "fromlist", "level"],
        ),
        // `complex(real=0, imag=0)`: the scalar type name is resolved as a
        // direct `builtins.complex(...)` call by the compiler (the annotation
        // machinery maps the bare name to `Type::Complex`), so the module
        // call dispatcher needs a function entry as well as the constant
        // below. Both spellings reach the same runtime class.
        f("complex", 0, 2, Type::Any),
        f("set", 0, 1, Type::Set),
        f("range", 1, 3, Type::Range),
        f("list", 0, 1, Type::List),
        f("tuple", 0, 1, Type::Tuple),
        // `dict([source], **kwargs)`: the single positional operand is a
        // mapping or an iterable of pairs, and every keyword name becomes an
        // entry layered on top (`dict(a=1)`, `dict({'a': 1}, b=2)`).
        kw_dynamic("dict", 0, 1, Type::Dict, &[]),
        f("sum", 1, 2, Type::Any),
        // `enumerate(iterable, start=0)`: the starting count may be passed by
        // name.
        kw("enumerate", 1, 2, Type::Any, &["iterable", "start"]),
        // `zip(*iterables, strict=False)`: the keyword-only `strict` flag is
        // kept for the runtime keyword dispatcher; every other keyword is
        // rejected there.
        kw_dynamic("zip", 0, usize::MAX, Type::Any, &[]),
        // `map(function, iterable, *iterables, strict=False)`: CPython 3.14
        // added the keyword-only `strict` flag. The name is preserved for the
        // runtime keyword dispatcher; every other keyword is rejected there.
        kw_dynamic("map", 2, usize::MAX, Type::Any, &[]),
        f("filter", 2, 2, Type::Any),
        f("bytes", 0, 3, Type::Bytes),
        f("bytearray", 0, 3, Type::Any),
        f("memoryview", 1, 1, Type::Any),
        f("iter", 1, 2, Type::Any),
        f("next", 1, 2, Type::Any),
        // `aiter(obj)` / `anext(aiterator[, default])`: the async builtins.
        f("aiter", 1, 1, Type::Any),
        f("anext", 1, 2, Type::Any),
        f("frozenset", 0, 1, Type::Set),
        f("getattr", 2, 3, Type::Any),
        f("hasattr", 2, 2, Type::Bool),
        f("max", 1, usize::MAX, Type::Any),
        f("min", 1, usize::MAX, Type::Any),
        f("sorted", 1, 1, Type::List),
        f("round", 1, 2, Type::Any),
        // `format(value, format_spec='')`: the specification defaults to the
        // empty string.
        kw("format", 1, 2, Type::Str, &["value", "format_spec"]),
        f("isinstance", 2, 2, Type::Bool),
        f("all", 1, 1, Type::Bool),
        f("any", 1, 1, Type::Bool),
        f("ord", 1, 1, Type::Int),
        f("chr", 1, 1, Type::Str),
        f("divmod", 2, 2, Type::Tuple),
        // `pow(base, exp, mod=None)`: two-argument exponentiation (the `**`
        // operator) and integer modular exponentiation. CPython 3.14 binds all
        // three parameters by name, and an explicit `mod=None` selects the
        // two-argument form.
        kw("pow", 2, 3, Type::Any, &["base", "exp", "mod"]),
        // Integer-base spellings: `hex`, `bin` and `oct` take exactly one
        // integer (including arbitrary-precision values) and return the
        // prefixed literal text.
        f("hex", 1, 1, Type::Str),
        f("bin", 1, 1, Type::Str),
        f("oct", 1, 1, Type::Str),
        f("callable", 1, 1, Type::Bool),
        // Descriptor factories (unqualified compiler builtins). `property`
        // keeps CPython's parameter names; the runtime accepts and does not
        // store the `doc` argument. Every slot defaults to `None`, so the
        // zero-argument form is valid.
        f("classmethod", 1, 1, Type::Any),
        f("staticmethod", 1, 1, Type::Any),
        kw(
            "property",
            0,
            4,
            Type::Any,
            &["fget", "fset", "fdel", "doc"],
        ),
        f("input", 0, 1, Type::Str),
        f("get_ipython", 0, 0, Type::Any),
        // `id` is both a compiler builtin (`Builtin::Id`) and an attribute of
        // the `builtins` module; the runtime dispatches both spellings to the
        // same identity encoding.
        f("id", 1, 1, Type::Int),
        // Attribute-only names (not unqualified compiler builtins).
        f("setattr", 3, 3, Type::None),
        f("delattr", 2, 2, Type::None),
        f("dir", 0, 1, Type::List),
        f("vars", 0, 1, Type::Dict),
        f("globals", 0, 0, Type::Dict),
        f("locals", 0, 0, Type::Dict),
        // `compile(source, filename, mode, flags=0, dont_inherit=False,
        // optimize=-1, *, _feature_version=-1)`: every parameter binds by
        // name.
        kw(
            "compile",
            3,
            6,
            Type::Any,
            &[
                "source",
                "filename",
                "mode",
                "flags",
                "dont_inherit",
                "optimize",
            ],
        ),
        f("issubclass", 2, 2, Type::Bool),
        // The builtins spelling of `io.open`; same CPython parameter list.
        kw(
            "open",
            1,
            8,
            Type::Any,
            &[
                "file",
                "mode",
                "buffering",
                "encoding",
                "errors",
                "newline",
                "closefd",
                "opener",
            ],
        ),
        // Internal native method bodies attached to the cached object/scalar
        // classes. They are not part of CPython's builtins namespace, but the
        // module dispatcher must be able to resolve a bound method value.
        f("__object_new__", 0, 1, Type::Any),
        // `object.__init__` tolerates the constructor arguments only when the
        // receiver's type overrides `object.__new__`; the runtime dispatch
        // decides, so the ABI accepts any count.
        f("__object_init__", 0, usize::MAX, Type::None),
        f("__exception_init__", 0, usize::MAX, Type::None),
        f("__exception_new__", 1, usize::MAX, Type::Any),
        f("__object_str__", 1, 1, Type::Str),
        f("__object_repr__", 1, 1, Type::Str),
        f("__object_format__", 1, 2, Type::Str),
        f("__object_eq__", 2, 2, Type::Bool),
        f("__object_ne__", 2, 2, Type::Bool),
        f("__object_hash__", 1, 1, Type::Int),
        f("__frozenset_hash__", 1, 1, Type::Int),
        f("__object_dir__", 1, 1, Type::List),
        f("__object_sizeof__", 1, 1, Type::Int),
        f("__object_reduce_ex__", 1, 2, Type::Any),
        f("__object_getattribute__", 2, 2, Type::Any),
        f("__scalar_new__", 1, 2, Type::Any),
        f("__scalar_format__", 1, 2, Type::Str),
        f("__scalar_repr__", 1, 1, Type::Str),
        f("__scalar_str__", 1, 1, Type::Str),
    ],
    constants: &[
        // Every exception class CPython exposes in `builtins` (plus the
        // IOError alias of OSError). Runtime-internal `CancelledError`,
        // `Skipped` and `XFailed` tags are deliberately absent: `asyncio` and
        // `unittest` expose their own spellings, so `builtins.__dict__` stays
        // CPython-compatible. The names resolve to the cached native classes.
        c("BaseException", Type::Any),
        c("Exception", Type::Any),
        c("ArithmeticError", Type::Any),
        c("AssertionError", Type::Any),
        c("AttributeError", Type::Any),
        c("BaseExceptionGroup", Type::Any),
        c("BlockingIOError", Type::Any),
        c("BrokenPipeError", Type::Any),
        c("BufferError", Type::Any),
        c("BytesWarning", Type::Any),
        c("ChildProcessError", Type::Any),
        c("ConnectionAbortedError", Type::Any),
        c("ConnectionError", Type::Any),
        c("ConnectionRefusedError", Type::Any),
        c("ConnectionResetError", Type::Any),
        c("DeprecationWarning", Type::Any),
        // Python 3.10's encoding warning, also re-exported by `warnings`.
        c("EncodingWarning", Type::Any),
        c("EOFError", Type::Any),
        c("ExceptionGroup", Type::Any),
        c("FileExistsError", Type::Any),
        c("FileNotFoundError", Type::Any),
        c("FloatingPointError", Type::Any),
        c("FutureWarning", Type::Any),
        c("GeneratorExit", Type::Any),
        c("ImportError", Type::Any),
        c("ImportWarning", Type::Any),
        c("IndentationError", Type::Any),
        c("IndexError", Type::Any),
        c("InterruptedError", Type::Any),
        c("IOError", Type::Any),
        c("IsADirectoryError", Type::Any),
        c("KeyError", Type::Any),
        c("KeyboardInterrupt", Type::Any),
        c("LookupError", Type::Any),
        c("MemoryError", Type::Any),
        c("ModuleNotFoundError", Type::Any),
        c("NameError", Type::Any),
        c("UnboundLocalError", Type::Any),
        c("NotADirectoryError", Type::Any),
        c("NotImplementedError", Type::Any),
        c("OSError", Type::Any),
        c("OverflowError", Type::Any),
        c("PendingDeprecationWarning", Type::Any),
        c("PermissionError", Type::Any),
        c("ProcessLookupError", Type::Any),
        c("RecursionError", Type::Any),
        c("ReferenceError", Type::Any),
        c("ResourceWarning", Type::Any),
        c("RuntimeError", Type::Any),
        // 3.13: raised when finalization allocates objects at interpreter exit.
        c("PythonFinalizationError", Type::Any),
        c("RuntimeWarning", Type::Any),
        c("StopAsyncIteration", Type::Any),
        c("StopIteration", Type::Any),
        c("SyntaxError", Type::Any),
        // 3.14: `compile()`'s private SyntaxError subclass for unfinished
        // source; `codeop` catches it as a bare builtins name.
        c("_IncompleteInputError", Type::Any),
        c("SyntaxWarning", Type::Any),
        c("SystemError", Type::Any),
        c("SystemExit", Type::Any),
        c("TabError", Type::Any),
        c("TimeoutError", Type::Any),
        c("TypeError", Type::Any),
        c("UnicodeDecodeError", Type::Any),
        c("UnicodeEncodeError", Type::Any),
        c("UnicodeError", Type::Any),
        c("UnicodeTranslateError", Type::Any),
        c("UnicodeWarning", Type::Any),
        c("UserWarning", Type::Any),
        c("ValueError", Type::Any),
        c("Warning", Type::Any),
        c("ZeroDivisionError", Type::Any),
        // Singleton values.
        c("None", Type::None),
        c("True", Type::Bool),
        c("False", Type::Bool),
        c("Ellipsis", Type::Any),
        c("NotImplemented", Type::Any),
        c("__debug__", Type::Bool),
        // Attribute-only builtin types used as values (`isinstance(x, slice)`)
        // and as constructors. The runtime serves the class values.
        c("complex", Type::Any),
        c("slice", Type::Any),
        // Python 3.15's immutable mapping. Pydantic 2.14 imports the name
        // behind a `sys.version_info >= (3, 15)` guard and keeps it in its
        // handler tables; the runtime provides a real constructible class so
        // the import and identity comparisons resolve (see the runtime's
        // `frozendict` implementation for the documented limitations).
        c("frozendict", Type::Any),
        // `object` is CPython's universal base class. It is a class value, not
        // a native function: `class C(object)`, `isinstance(x, object)` and
        // `object()` all need the runtime class. The bare name resolves like
        // every other `builtins` constant.
        c("object", Type::Any),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn dict_accepts_dynamic_keywords() {
        let spec = function("builtins", "dict").expect("builtins.dict");
        assert_eq!((spec.min_args, spec.max_args), (0, 1));
        assert!(
            spec.dynamic_keywords,
            "every keyword name of dict() is an entry"
        );
        assert!(spec.params.is_empty());
    }
}
