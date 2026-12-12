//! `io` supplemental call specs.
//!
//! The stream classes attach native method values whose `FunctionBody::Native`
//! names (`StringIO.write`, `TextIOWrapper.read`, ...) are not module-level
//! functions; the central spec table does not declare them, so this table
//! resolves their arities for `inspect` and the native-call cache.

use hydro_ir::stdlib;

/// The names the central spec table does not declare.
pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "IncrementalNewlineDecoder.__init__",
        stdlib::FunctionSpec {
            name: "IncrementalNewlineDecoder.__init__",
            min_args: 2,
            max_args: 4,
            ret: hydro_ir::Type::None,
            params: &["self", "decoder", "translate", "errors"],
            dynamic_keywords: false,
        },
    ),
    (
        "IncrementalNewlineDecoder.decode",
        stdlib::FunctionSpec {
            name: "IncrementalNewlineDecoder.decode",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::Str,
            params: &["self", "input", "final"],
            dynamic_keywords: false,
        },
    ),
    (
        "IncrementalNewlineDecoder.getstate",
        stdlib::FunctionSpec {
            name: "IncrementalNewlineDecoder.getstate",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Tuple,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "IncrementalNewlineDecoder.setstate",
        stdlib::FunctionSpec {
            name: "IncrementalNewlineDecoder.setstate",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "IncrementalNewlineDecoder.reset",
        stdlib::FunctionSpec {
            name: "IncrementalNewlineDecoder.reset",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.__init__",
        stdlib::FunctionSpec {
            name: "StringIO.__init__",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.write",
        stdlib::FunctionSpec {
            name: "StringIO.write",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.read",
        stdlib::FunctionSpec {
            name: "StringIO.read",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Str,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.readline",
        stdlib::FunctionSpec {
            name: "StringIO.readline",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Str,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.readlines",
        stdlib::FunctionSpec {
            name: "StringIO.readlines",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::List,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.getvalue",
        stdlib::FunctionSpec {
            name: "StringIO.getvalue",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Str,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.truncate",
        stdlib::FunctionSpec {
            name: "StringIO.truncate",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.seek",
        stdlib::FunctionSpec {
            name: "StringIO.seek",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.tell",
        stdlib::FunctionSpec {
            name: "StringIO.tell",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.close",
        stdlib::FunctionSpec {
            name: "StringIO.close",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.flush",
        stdlib::FunctionSpec {
            name: "StringIO.flush",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.readable",
        stdlib::FunctionSpec {
            name: "StringIO.readable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.writable",
        stdlib::FunctionSpec {
            name: "StringIO.writable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.seekable",
        stdlib::FunctionSpec {
            name: "StringIO.seekable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.__enter__",
        stdlib::FunctionSpec {
            name: "StringIO.__enter__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "StringIO.__exit__",
        stdlib::FunctionSpec {
            name: "StringIO.__exit__",
            min_args: 4,
            max_args: 4,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.__init__",
        stdlib::FunctionSpec {
            name: "BytesIO.__init__",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.write",
        stdlib::FunctionSpec {
            name: "BytesIO.write",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.read",
        stdlib::FunctionSpec {
            name: "BytesIO.read",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Bytes,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.readline",
        stdlib::FunctionSpec {
            name: "BytesIO.readline",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Bytes,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.readlines",
        stdlib::FunctionSpec {
            name: "BytesIO.readlines",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::List,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.getvalue",
        stdlib::FunctionSpec {
            name: "BytesIO.getvalue",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bytes,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.seek",
        stdlib::FunctionSpec {
            name: "BytesIO.seek",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.tell",
        stdlib::FunctionSpec {
            name: "BytesIO.tell",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.close",
        stdlib::FunctionSpec {
            name: "BytesIO.close",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.flush",
        stdlib::FunctionSpec {
            name: "BytesIO.flush",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.readable",
        stdlib::FunctionSpec {
            name: "BytesIO.readable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.writable",
        stdlib::FunctionSpec {
            name: "BytesIO.writable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.seekable",
        stdlib::FunctionSpec {
            name: "BytesIO.seekable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.__enter__",
        stdlib::FunctionSpec {
            name: "BytesIO.__enter__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BytesIO.__exit__",
        stdlib::FunctionSpec {
            name: "BytesIO.__exit__",
            min_args: 4,
            max_args: 4,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.read",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.read",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Str,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.readline",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.readline",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Str,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.readlines",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.readlines",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::List,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.write",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.write",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.writelines",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.writelines",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.close",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.close",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.flush",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.flush",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.seek",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.seek",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.tell",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.tell",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.readable",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.readable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.writable",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.writable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.seekable",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.seekable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.isatty",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.isatty",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.fileno",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.fileno",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.detach",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.detach",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.__enter__",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.__enter__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.__exit__",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.__exit__",
            min_args: 4,
            max_args: 4,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.__iter__",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.__iter__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "TextIOWrapper.__next__",
        stdlib::FunctionSpec {
            name: "TextIOWrapper.__next__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Str,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.read",
        stdlib::FunctionSpec {
            name: "BufferedRandom.read",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Bytes,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.readline",
        stdlib::FunctionSpec {
            name: "BufferedRandom.readline",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Bytes,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.write",
        stdlib::FunctionSpec {
            name: "BufferedRandom.write",
            min_args: 2,
            max_args: 2,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.seek",
        stdlib::FunctionSpec {
            name: "BufferedRandom.seek",
            min_args: 2,
            max_args: 3,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.tell",
        stdlib::FunctionSpec {
            name: "BufferedRandom.tell",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.truncate",
        stdlib::FunctionSpec {
            name: "BufferedRandom.truncate",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Int,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.flush",
        stdlib::FunctionSpec {
            name: "BufferedRandom.flush",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.close",
        stdlib::FunctionSpec {
            name: "BufferedRandom.close",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.readable",
        stdlib::FunctionSpec {
            name: "BufferedRandom.readable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.writable",
        stdlib::FunctionSpec {
            name: "BufferedRandom.writable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.seekable",
        stdlib::FunctionSpec {
            name: "BufferedRandom.seekable",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.__enter__",
        stdlib::FunctionSpec {
            name: "BufferedRandom.__enter__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "BufferedRandom.__exit__",
        stdlib::FunctionSpec {
            name: "BufferedRandom.__exit__",
            min_args: 4,
            max_args: 4,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "IOBase.__enter__",
        stdlib::FunctionSpec {
            name: "IOBase.__enter__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "IOBase.__exit__",
        stdlib::FunctionSpec {
            name: "IOBase.__exit__",
            min_args: 4,
            max_args: 4,
            ret: hydro_ir::Type::Any,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "IOBase.close",
        stdlib::FunctionSpec {
            name: "IOBase.close",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::None,
            params: &[],
            dynamic_keywords: false,
        },
    ),
    (
        "IOBase.closed",
        stdlib::FunctionSpec {
            name: "IOBase.closed",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &[],
            dynamic_keywords: false,
        },
    ),
];

/// Resolves a supplemental entry by its module-prefixed suffix.
pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
