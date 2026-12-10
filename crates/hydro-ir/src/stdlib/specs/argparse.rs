//! `argparse` stdlib module spec.

use super::super::prelude::*;

pub static ARGPARSE: ModuleSpec = ModuleSpec {
    name: "argparse",
    functions: &[
        kw(
            "ArgumentParser",
            0,
            15,
            Type::Any,
            &[
                "prog",
                "usage",
                "description",
                "epilog",
                "parents",
                "formatter_class",
                "prefix_chars",
                "fromfile_prefix_chars",
                "argument_default",
                "conflict_handler",
                "add_help",
                "allow_abbrev",
                "exit_on_error",
                "suggest_on_error",
                "color",
            ],
        ),
        kw_dynamic("Namespace", 0, 0, Type::Any, &[]),
        kw(
            "FileType",
            0,
            4,
            Type::Any,
            &["mode", "bufsize", "encoding", "errors"],
        ),
        // `_get_action_name(argument)`: the display name of an action.
        f("_get_action_name", 1, 1, Type::Any),
        // `_`: the `gettext.gettext` alias argparse imports.
        f("_", 1, 1, Type::Str),
        // Native method body of `argparse.Action` (dispatched by full name
        // when a bound method crosses the native call path).
        f("Action.__repr__", 1, 1, Type::Str),
        f("handle.add_argument", 1, usize::MAX, Type::Any),
        f("handle.add_parser", 1, usize::MAX, Type::Any),
        f("handle.add_argument_group", 1, usize::MAX, Type::Any),
        f("handle.add_mutually_exclusive_group", 1, usize::MAX, Type::Any),
        f("Namespace.__eq__", 2, 2, Type::Bool),
        f("Namespace.__ne__", 2, 2, Type::Bool),
        f("Namespace.__contains__", 2, 2, Type::Bool),
        f("Namespace.__repr__", 1, 1, Type::Str),
        // Full native method names used by bound `super()` parser methods.
        f("ArgumentParser.add_argument", 0, usize::MAX, Type::Any),
        f(
            "ArgumentParser.add_argument_group",
            0,
            usize::MAX,
            Type::Any,
        ),
        f(
            "ArgumentParser.add_mutually_exclusive_group",
            0,
            usize::MAX,
            Type::Any,
        ),
        f("ArgumentParser.add_subparsers", 0, usize::MAX, Type::Any),
        f("ArgumentParser.set_defaults", 0, usize::MAX, Type::Any),
        f("ArgumentParser.get_default", 0, usize::MAX, Type::Any),
        f("ArgumentParser.parse_args", 0, usize::MAX, Type::Any),
        f("ArgumentParser.parse_known_args", 0, usize::MAX, Type::Any),
        f(
            "ArgumentParser.parse_intermixed_args",
            0,
            usize::MAX,
            Type::Any,
        ),
        f(
            "ArgumentParser.parse_known_intermixed_args",
            0,
            usize::MAX,
            Type::Any,
        ),
        f("ArgumentParser.print_help", 0, usize::MAX, Type::Any),
        f("ArgumentParser.print_usage", 0, usize::MAX, Type::Any),
        f("ArgumentParser.format_help", 0, usize::MAX, Type::Any),
        f("ArgumentParser.format_usage", 0, usize::MAX, Type::Any),
        f("ArgumentParser.error", 0, usize::MAX, Type::Any),
        f("ArgumentParser.exit", 0, usize::MAX, Type::Any),
        f("ArgumentParser.__repr__", 0, usize::MAX, Type::Any),
    ],
    constants: &[
        // `ArgumentParser` and `Namespace` are real classes so that
        // `class Parser(argparse.ArgumentParser)` and `vars(ns)` work like
        // CPython; the runtime builds/caches the class values.
        c("ArgumentParser", Type::Any),
        c("Namespace", Type::Any),
        c("SUPPRESS", Type::Any),
        // `argparse.ArgumentTypeError`: the exception `type=` callables raise.
        c("ArgumentTypeError", Type::Any),
        // `PARSER`: the `nargs` sentinel string `'A...'`; `_sys` is the
        // `sys` module alias argparse imports.
        c("PARSER", Type::Str),
        c("_sys", Type::Any),
        c("__all__", Type::List),
        // `argparse.REMAINDER`: the `nargs` sentinel string that collects all
        // remaining arguments.
        c("REMAINDER", Type::Str),
        c("HelpFormatter", Type::Any),
        c("RawTextHelpFormatter", Type::Any),
        c("RawDescriptionHelpFormatter", Type::Any),
        c("ArgumentDefaultsHelpFormatter", Type::Any),
        c("MetavarTypeHelpFormatter", Type::Any),
        c("Action", Type::Any),
        c("BooleanOptionalAction", Type::Any),
        // `argparse.ArgumentError`: the exception raised for a bad argument
        // definition or value.
        c("ArgumentError", Type::Any),
    ],
};
