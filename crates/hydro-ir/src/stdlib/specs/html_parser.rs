//! `html.parser` stdlib module spec.

use super::super::prelude::*;

/// `html.parser`: the `HTMLParser` class.
///
/// `HTMLParser(*, convert_charrefs=True, scripting=False)` feeds markup to
/// `handle_starttag`/`handle_data`/... callbacks; the runtime implements the
/// parser natively.
pub static HTML_PARSER: ModuleSpec = ModuleSpec {
    name: "html.parser",
    functions: &[kw(
        "HTMLParser",
        0,
        2,
        Type::Any,
        &["convert_charrefs", "scripting"],
    )],
    constants: &[c("__all__", Type::List)],
};
