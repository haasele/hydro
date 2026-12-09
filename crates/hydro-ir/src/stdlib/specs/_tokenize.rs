//! `_tokenize` stdlib module spec.

use super::super::prelude::*;

/// `_tokenize`: only the C tokenizer iterator name is exposed, and calling it
/// raises `NotImplementedError`; Hydro never fabricates tokens.
pub static _TOKENIZE: ModuleSpec = ModuleSpec {
    name: "_tokenize",
    functions: &[
        kw(
            "TokenizerIter",
            1,
            3,
            Type::Any,
            &["source", "encoding", "extra_tokens"],
        ),
        // Native method bodies of the `TokenizerIter` object.
        f("_tokenizeriter_next", 1, 1, Type::Any),
        f("_tokenizeriter_iter", 1, 1, Type::Any),
        f("_tokenizeriter_set_extra_tokens", 2, 2, Type::None),
    ],
    constants: &[],
};
