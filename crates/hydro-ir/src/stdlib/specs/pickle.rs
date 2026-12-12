//! `pickle` stdlib module spec.

use super::super::prelude::*;

/// `pickle`: the HYD1 textual format. `dumps`/`dump` accept CPython's
/// `protocol` keyword (the format itself is version-independent, so the value
/// is validated but never changes the output), `dump` writes the payload to a
/// file object, and `load` reads it back from one.
pub(crate) static PICKLE_FUNCTIONS: [FunctionSpec; 14] = [
        kw("dumps", 1, 2, Type::Bytes, &["obj", "protocol"]),
        // `dump(obj, file, protocol=None, *, fix_imports=True,
        // buffer_callback=None)`: the two keyword-only parameters are accepted
        // and ignored because HYD1 has no import table or out-of-band buffers.
        kw(
            "dump",
            2,
            5,
            Type::None,
            &["obj", "file", "protocol", "fix_imports", "buffer_callback"],
        ),
        f("loads", 1, 1, Type::Any),
        f("_loads", 1, 1, Type::Any),
        f("_dumps", 1, 2, Type::Bytes),
        f("_load", 1, 5, Type::Any),
        f("_dump", 2, 5, Type::None),
        // `load(file, *, fix_imports=True, encoding="ASCII",
        // errors="strict", buffers=None)`: reads the HYD1 payload back from a
        // file object. The keyword-only options are accepted for signature
        // compatibility; HYD1 carries its own text encoding and has no
        // out-of-band buffers.
        kw(
            "load",
            1,
            5,
            Type::Any,
            &["file", "fix_imports", "encoding", "errors", "buffers"],
        ),
        // `Pickler(file, protocol=None, *, fix_imports=True,
        // buffer_callback=None)`: the streaming writer class. Declared as a
        // module function so `pickle.Pickler(...)` lowers as a module call;
        // the runtime value is the class.
        kw("Pickler", 1, 2, Type::Any, &["file", "protocol"]),
        // `pickle._Pickler`: CPython's pure-Python writer. HYD1 has one
        // writer implementation, exposed as the base class of `Pickler`;
        // subclasses inherit the constructor, `dump`, `clear_memo`,
        // `persistent_id` and the class-level `dispatch`/`dispatch_table`
        // mappings.
        kw("_Pickler", 1, 2, Type::Any, &["file", "protocol"]),
        // `pickle._Unpickler(file, *, fix_imports=True, encoding="ASCII",
        // errors="strict", buffers=None)`: CPython's pure-Python reader.
        // pandas defines `class Unpickler(pickle._Unpickler)` and evaluates
        // `pickle._Unpickler.dispatch.copy()` at import time, so the runtime
        // value is a real, subclassable class carrying `dispatch`,
        // `dispatch_table`, `load`, `loads`, `find_class` and
        // `persistent_load`.
        kw(
            "_Unpickler",
            1,
            5,
            Type::Any,
            &["file", "fix_imports", "encoding", "errors", "buffers"],
        ),
        // `Unpickler(file, *, fix_imports=True, encoding="ASCII",
        // errors="strict", buffers=None)`: the streaming reader. Declared as
        // a module function so `pickle.Unpickler(...)` lowers as a module
        // call; the runtime value is the cached class and applies its own
        // defaults for the keyword-only options.
        kw(
            "Unpickler",
            1,
            5,
            Type::Any,
            &["file", "fix_imports", "encoding", "errors", "buffers"],
        ),
        // `decode_long(data, bytes=None)`: the `pickletools` helper that
        // rebuilds a little-endian two's-complement integer. `bytes` is a
        // keyword-only compatibility slot.
        f("decode_long", 1, 2, Type::Any),
        // `PickleBuffer(buffer)`: the out-of-band buffer wrapper. The runtime
        // value is a real class carrying `raw`/`release`; the module call
        // constructs it (there is no PEP 688 buffer protocol export yet).
        // CPython raises `TypeError` for a missing argument at run time, so
        // the static minimum stays at zero and the runtime dispatch guards
        // the empty call.
        f("PickleBuffer", 0, 1, Type::Any),
];

pub(crate) static PICKLE_CONSTANTS: [ConstantSpec; 77] = [
        // `pickle.DEFAULT_PROTOCOL`: the protocol `dump`/`dumps` use when none
        // is given; `HIGHEST_PROTOCOL` is the newest one this runtime writes.
        c("DEFAULT_PROTOCOL", Type::Int),
        c("HIGHEST_PROTOCOL", Type::Int),
        // `pickle.__all__`: the exported name list (`from pickle import *`).
        c("__all__", Type::List),
        // The pickling exception classes; the runtime maps all three to its
        // cached pickling-error class.
        c("PickleError", Type::Any),
        c("PicklingError", Type::Any),
        c("UnpicklingError", Type::Any),
        // `pickle.bytes_types`: the byte-like types `loads` accepts
        // (`(bytes, bytearray)` in CPython).
        c("bytes_types", Type::Any),
        // CPython 3.14's one-byte opcode constants (`REDUCE = b'R'`, ...).
        // `pickle.__all__` extends with every uppercase name, and consumers
        // such as pandas' `compat/pickle_compat.py` build their dispatch table
        // with `pickle.REDUCE[0]` / `pickle.NEWOBJ[0]`, so the names must be
        // part of the module surface. The values are `bytes`; the runtime
        // serves them from its opcode table (HYD1 itself has no opcode
        // stream).
        c("ADDITEMS", Type::Any),
        c("APPEND", Type::Any),
        c("APPENDS", Type::Any),
        c("BINBYTES", Type::Any),
        c("BINBYTES8", Type::Any),
        c("BINFLOAT", Type::Any),
        c("BINGET", Type::Any),
        c("BININT", Type::Any),
        c("BININT1", Type::Any),
        c("BININT2", Type::Any),
        c("BINPERSID", Type::Any),
        c("BINPUT", Type::Any),
        c("BINSTRING", Type::Any),
        c("BINUNICODE", Type::Any),
        c("BINUNICODE8", Type::Any),
        c("BUILD", Type::Any),
        c("BYTEARRAY8", Type::Any),
        c("DICT", Type::Any),
        c("DUP", Type::Any),
        c("EMPTY_DICT", Type::Any),
        c("EMPTY_LIST", Type::Any),
        c("EMPTY_SET", Type::Any),
        c("EMPTY_TUPLE", Type::Any),
        c("EXT1", Type::Any),
        c("EXT2", Type::Any),
        c("EXT4", Type::Any),
        c("FALSE", Type::Any),
        c("FLOAT", Type::Any),
        c("FRAME", Type::Any),
        c("FROZENSET", Type::Any),
        c("GET", Type::Any),
        c("GLOBAL", Type::Any),
        c("INST", Type::Any),
        c("INT", Type::Any),
        c("LIST", Type::Any),
        c("LONG", Type::Any),
        c("LONG1", Type::Any),
        c("LONG4", Type::Any),
        c("LONG_BINGET", Type::Any),
        c("LONG_BINPUT", Type::Any),
        c("MARK", Type::Any),
        c("MEMOIZE", Type::Any),
        c("NEWFALSE", Type::Any),
        c("NEWOBJ", Type::Any),
        c("NEWOBJ_EX", Type::Any),
        c("NEWTRUE", Type::Any),
        c("NEXT_BUFFER", Type::Any),
        c("NONE", Type::Any),
        c("OBJ", Type::Any),
        c("PERSID", Type::Any),
        c("POP", Type::Any),
        c("POP_MARK", Type::Any),
        c("PROTO", Type::Any),
        c("PUT", Type::Any),
        c("READONLY_BUFFER", Type::Any),
        c("REDUCE", Type::Any),
        c("SETITEM", Type::Any),
        c("SETITEMS", Type::Any),
        c("SHORT_BINBYTES", Type::Any),
        c("SHORT_BINSTRING", Type::Any),
        c("SHORT_BINUNICODE", Type::Any),
        c("STACK_GLOBAL", Type::Any),
        c("STOP", Type::Any),
        c("STRING", Type::Any),
        c("TRUE", Type::Any),
        c("TUPLE", Type::Any),
        c("TUPLE1", Type::Any),
        c("TUPLE2", Type::Any),
        c("TUPLE3", Type::Any),
        c("UNICODE", Type::Any),
];

pub static PICKLE: ModuleSpec = ModuleSpec {
    name: "pickle",
    functions: &PICKLE_FUNCTIONS,
    constants: &PICKLE_CONSTANTS,
};
