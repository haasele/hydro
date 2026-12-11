//! `readline` stdlib module spec.

use super::super::prelude::*;

/// `readline`: GNU readline command-line editing and history. The module is
/// only importable when the real library is present; every entry is
/// positional as in CPython's C module.
pub static READLINE: ModuleSpec = ModuleSpec {
    name: "readline",
    functions: &[
        f("parse_and_bind", 1, 1, Type::None),
        f("get_line_buffer", 0, 0, Type::Str),
        f("insert_text", 1, 1, Type::None),
        f("read_history_file", 0, 1, Type::None),
        f("write_history_file", 0, 1, Type::None),
        f("add_history", 1, 1, Type::None),
        // `get_history_item(index)`: the 1-based history entry as `str`, or
        // `None` when the index is out of range.
        f("get_history_item", 1, 1, Type::Any),
        // `set_startup_hook(function=None)`: installs (or clears) the hook
        // libreadline calls before the first prompt of a line-editing session.
        f("set_startup_hook", 0, 1, Type::None),
        f("clear_history", 0, 0, Type::None),
        f("get_history_length", 0, 0, Type::Int),
        f("set_history_length", 1, 1, Type::None),
        f("get_completer", 0, 0, Type::Any),
        f("set_completer", 0, 1, Type::None),
        f("get_begidx", 0, 0, Type::Int),
        f("get_endidx", 0, 0, Type::Int),
        f("set_completer_delims", 1, 1, Type::None),
        f("get_completer_delims", 0, 0, Type::Str),
        f("set_auto_history", 1, 1, Type::None),
        f("get_current_history_length", 0, 0, Type::Int),
        // `redisplay()`: the readline front end is always non-interactive
        // here; the call succeeds and redraws nothing.
        f("redisplay", 0, 1, Type::None),
    ],
    constants: &[
        c("backend", Type::Str),
        // `_READLINE_VERSION`/`_READLINE_RUNTIME_VERSION`: the linked
        // library's numeric version, and `_READLINE_LIBRARY_VERSION`: its
        // banner string. CPython's official test branches on these.
        c("_READLINE_VERSION", Type::Int),
        c("_READLINE_RUNTIME_VERSION", Type::Int),
        c("_READLINE_LIBRARY_VERSION", Type::Str),
    ],
};
