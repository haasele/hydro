//! `getopt` stdlib module spec.

use super::super::prelude::*;

/// `getopt`: C-style command-line option parsing.
pub static GETOPT: ModuleSpec = ModuleSpec {
    name: "getopt",
    functions: &[
        kw(
            "getopt",
            2,
            3,
            Type::Tuple,
            &["args", "shortopts", "longopts"],
        ),
        kw(
            "gnu_getopt",
            2,
            3,
            Type::Tuple,
            &["args", "shortopts", "longopts"],
        ),
        // `short_has_arg(opt, shortopts)` / `long_has_args(opt, longopts)`:
        // the option-spec classifiers `getopt` itself uses.
        f("short_has_arg", 2, 2, Type::Bool),
        f("long_has_args", 2, 2, Type::Tuple),
        // `do_longs(opts, opt, longopts, args)` /
        // `do_shorts(opts, optstring, shortopts, args)`.
        f("do_longs", 4, 4, Type::Tuple),
        f("do_shorts", 4, 4, Type::Tuple),
        // `GetoptError.__init__(self, msg='', opt='')`: the exception class's
        // CPython constructor, which stores `.msg`/`.opt` and keeps
        // `args == (msg,)` so `str(error)` is the message.
        kw(
            "GetoptError.__init__",
            1,
            3,
            Type::Any,
            &["self", "msg", "opt"],
        ),
    ],
    constants: &[
        // `GetoptError`: the `Exception` subclass `getopt` raises; `error` is
        // CPython's additional module-level alias for the same class.
        c("GetoptError", Type::Any),
        c("error", Type::Any),
    ],
};
