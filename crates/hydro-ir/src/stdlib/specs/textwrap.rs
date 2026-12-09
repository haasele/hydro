//! `textwrap` stdlib module spec.

use super::super::prelude::*;

/// `textwrap`: text wrapping and indentation helpers.
///
/// `wrap`/`fill`/`shorten` accept the full `TextWrapper` keyword set, and
/// `TextWrapper` is declared as a constructor function (its runtime value is
/// the cached native class). Parameter order matches the runtime slot layout:
/// `width`, `initial_indent`, `subsequent_indent`, `expand_tabs`,
/// `replace_whitespace`, `fix_sentence_endings`, `break_long_words`,
/// `break_on_hyphens`, `drop_whitespace`, `tabsize`, `max_lines`,
/// `placeholder`. The maximum arity equals the parameter count because
/// compiled keyword calls pad every slot with `None`.
pub static TEXTWRAP: ModuleSpec = ModuleSpec {
    name: "textwrap",
    functions: &[
        f("dedent", 1, 1, Type::Str),
        // `_textwrap_split(text, sep)`: Hydro's spelling of CPython's
        // module-private `_split` chunk/separator helper.
        f("_textwrap_split", 2, 2, Type::List),
        kw("indent", 2, 3, Type::Str, &["text", "prefix", "predicate"]),
        kw(
            "wrap",
            1,
            13,
            Type::List,
            &[
                "text",
                "width",
                "initial_indent",
                "subsequent_indent",
                "expand_tabs",
                "replace_whitespace",
                "fix_sentence_endings",
                "break_long_words",
                "break_on_hyphens",
                "drop_whitespace",
                "tabsize",
                "max_lines",
                "placeholder",
            ],
        ),
        kw(
            "fill",
            1,
            13,
            Type::Str,
            &[
                "text",
                "width",
                "initial_indent",
                "subsequent_indent",
                "expand_tabs",
                "replace_whitespace",
                "fix_sentence_endings",
                "break_long_words",
                "break_on_hyphens",
                "drop_whitespace",
                "tabsize",
                "max_lines",
                "placeholder",
            ],
        ),
        kw(
            "shorten",
            2,
            13,
            Type::Str,
            &[
                "text",
                "width",
                "initial_indent",
                "subsequent_indent",
                "expand_tabs",
                "replace_whitespace",
                "fix_sentence_endings",
                "break_long_words",
                "break_on_hyphens",
                "drop_whitespace",
                "tabsize",
                "max_lines",
                "placeholder",
            ],
        ),
        kw(
            "TextWrapper",
            0,
            12,
            Type::Any,
            &[
                "width",
                "initial_indent",
                "subsequent_indent",
                "expand_tabs",
                "replace_whitespace",
                "fix_sentence_endings",
                "break_long_words",
                "break_on_hyphens",
                "drop_whitespace",
                "tabsize",
                "max_lines",
                "placeholder",
            ],
        ),
        // `TextWrapper.wrap`/`fill` instance methods: the receiver and the
        // text are the only arguments; the options come from the instance.
        f("_textwrapper_wrap", 2, 2, Type::List),
        f("_textwrapper_fill", 2, 2, Type::Str),
    ],
    constants: &[],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn textwrap_specs_cover_the_textwrapper_keyword_surface() {
        const OPTIONS: &[&str] = &[
            "width",
            "initial_indent",
            "subsequent_indent",
            "expand_tabs",
            "replace_whitespace",
            "fix_sentence_endings",
            "break_long_words",
            "break_on_hyphens",
            "drop_whitespace",
            "tabsize",
            "max_lines",
            "placeholder",
        ];

        let dedent = function("textwrap", "dedent").expect("textwrap.dedent");
        assert_eq!(
            (dedent.min_args, dedent.max_args, dedent.ret),
            (1, 1, Type::Str)
        );
        let indent = function("textwrap", "indent").expect("textwrap.indent");
        assert_eq!((indent.min_args, indent.max_args), (2, 3));
        assert_eq!(indent.params, &["text", "prefix", "predicate"][..]);

        for (name, ret) in [("wrap", Type::List), ("fill", Type::Str)] {
            let spec = function("textwrap", name).unwrap_or_else(|| panic!("textwrap.{name}"));
            assert_eq!((spec.min_args, spec.max_args, spec.ret), (1, 13, ret));
            assert_eq!(spec.params.len(), 13, "{name} pads every option slot");
            assert_eq!(spec.params[0], "text");
            assert_eq!(&spec.params[1..], OPTIONS, "{name}");
        }
        let shorten = function("textwrap", "shorten").expect("textwrap.shorten");
        assert_eq!(
            (shorten.min_args, shorten.max_args, shorten.ret),
            (2, 13, Type::Str)
        );
        assert_eq!(&shorten.params[1..], OPTIONS);

        let wrapper = function("textwrap", "TextWrapper").expect("textwrap.TextWrapper");
        assert_eq!(
            (wrapper.min_args, wrapper.max_args, wrapper.ret),
            (0, 12, Type::Any)
        );
        assert_eq!(wrapper.params, OPTIONS);

        let method_wrap = function("textwrap", "_textwrapper_wrap").expect("_textwrapper_wrap");
        assert_eq!(
            (method_wrap.min_args, method_wrap.max_args, method_wrap.ret),
            (2, 2, Type::List)
        );
        let method_fill = function("textwrap", "_textwrapper_fill").expect("_textwrapper_fill");
        assert_eq!(
            (method_fill.min_args, method_fill.max_args, method_fill.ret),
            (2, 2, Type::Str)
        );
    }
}
