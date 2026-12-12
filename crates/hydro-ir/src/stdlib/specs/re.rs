//! `re` stdlib module spec.

use super::super::prelude::*;

pub(crate) static RE_MODULE_FUNCTIONS: [FunctionSpec; 17] = [
        // `search`/`match`/`fullmatch(pattern, string, flags=0)` and
        // `findall(pattern, string, flags=0)`: the optional trailing flags
        // argument is positional (`re.search(pat, text, re.I)`), which the
        // runtime forwards to the regex builder.
        kw("search", 2, 3, Type::Any, &["pattern", "string", "flags"]),
        kw("match", 2, 3, Type::Any, &["pattern", "string", "flags"]),
        kw("fullmatch", 2, 3, Type::Any, &["pattern", "string", "flags"]),
        kw("findall", 2, 3, Type::List, &["pattern", "string", "flags"]),
        // `sub(pattern, repl, string, count=0, flags=0)`: the result is the
        // same kind as the input string, so a bytes pattern/subject returns
        // bytes. The static table has no overload channel, so the return is
        // dynamic (the runtime returns `bytes` for bytes patterns). Every
        // documented parameter is keyword-bindable (`mdurl` passes
        // `flags=re.IGNORECASE`).
        kw(
            "sub",
            3,
            6,
            Type::Any,
            &["pattern", "repl", "string", "count", "flags"],
        ),
        kw(
            "subn",
            3,
            6,
            Type::Tuple,
            &["pattern", "repl", "string", "count", "flags"],
        ),
        kw(
            "split",
            2,
            5,
            Type::List,
            &["pattern", "string", "maxsplit", "flags"],
        ),
        f("purge", 0, 0, Type::None),
        f("escape", 1, 1, Type::Any),
        // `compile(pattern, flags=0)`; the runtime forwards the flags to the
        // regex builder. `_compile` is the cache-aware internal spelling.
        // The six-argument form is the private `_sre.compile(pattern, flags,
        // code, groups, groupindex, indexgroup)` slot, reached through the
        // `_sre` alias; the runtime validates it separately.
        kw("compile", 1, 6, Type::Any, &["pattern", "flags"]),
        f("_compile", 2, 2, Type::Any),
        // The private `_sre` helpers exercised by `test_re.test_case_helpers`
        // and `test_sre_template_invalid_group_index`.
        f("ascii_tolower", 1, 1, Type::Int),
        f("unicode_tolower", 1, 1, Type::Int),
        f("ascii_iscased", 1, 1, Type::Bool),
        f("unicode_iscased", 1, 1, Type::Bool),
        f("template", 1, 2, Type::Any),
        // `finditer(pattern, string, flags=0)`: a lazy iterator over the
        // non-overlapping matches. `flags` may be passed by keyword, which
        // rich does (`flags=re.MULTILINE`).
        kw(
            "finditer",
            2,
            3,
            Type::Any,
            &["pattern", "string", "flags"],
        ),
];

pub(crate) static RE_MODULE_CONSTANTS: [ConstantSpec; 32] = [
    // The `RegexFlag` members, with CPython's numeric values. They are plain
    // tagged ints: the runtime reads the bits it understands.
        // The `_sre` C-module surface (it aliases this module's table).
        c("MAGIC", Type::Int),
        c("MAXREPEAT", Type::Int),
        c("MAXGROUPS", Type::Int),
        c("CODESIZE", Type::Int),
        c("NOFLAG", Type::Int),
        c("TEMPLATE", Type::Int),
        c("T", Type::Int),
        c("IGNORECASE", Type::Int),
        c("I", Type::Int),
        c("LOCALE", Type::Int),
        c("L", Type::Int),
        c("MULTILINE", Type::Int),
        c("M", Type::Int),
        c("DOTALL", Type::Int),
        c("S", Type::Int),
        c("UNICODE", Type::Int),
        c("U", Type::Int),
        c("VERBOSE", Type::Int),
        c("X", Type::Int),
        c("ASCII", Type::Int),
        c("A", Type::Int),
        c("DEBUG", Type::Int),
        // The compiled-pattern and match classes. They are the cached classes
        // `type()` reports for those values, so `isinstance(p, re.Pattern)`
        // and `isinstance(m, re.Match)` hold; neither can be instantiated.
        c("Pattern", Type::Any),
        c("Match", Type::Any),
        // `re.Scanner`: the simple lexical scanner class.
        c("Scanner", Type::Any),
        // `re.error` and its modern `PatternError` alias, plus the
        // `RegexFlag` IntFlag class.
        c("error", Type::Any),
        c("PatternError", Type::Any),
        c("RegexFlag", Type::Any),
        c("__all__", Type::List),
        // The private namespaces the deprecated `sre_compile`/
        // `sre_constants`/`sre_parse` wrappers import.
        c("_compiler", Type::Any),
        c("_constants", Type::Any),
        c("_parser", Type::Any),
];

pub static RE: ModuleSpec = ModuleSpec {
    name: "re",
    functions: &RE_MODULE_FUNCTIONS,
    constants: &RE_MODULE_CONSTANTS,
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn re_pattern_and_match_are_registered() {
        assert_eq!(constant("re", "Pattern").expect("Pattern").ty, Type::Any);
        assert_eq!(constant("re", "Match").expect("Match").ty, Type::Any);
    }

#[test]
    fn re_flags_are_registered_as_ints() {
        for name in [
            "NOFLAG",
            "TEMPLATE",
            "T",
            "IGNORECASE",
            "I",
            "LOCALE",
            "L",
            "MULTILINE",
            "M",
            "DOTALL",
            "S",
            "UNICODE",
            "U",
            "VERBOSE",
            "X",
            "ASCII",
            "A",
            "DEBUG",
        ] {
            assert_eq!(constant("re", name).expect(name).ty, Type::Int, "{name}");
        }
        // `compile(pattern, flags=0)` takes the optional flag argument.
        let compile = function("re", "compile").expect("re.compile");
        assert_eq!((compile.min_args, compile.max_args), (1, 6));
        // `re.search(pat, text, re.I)`: the flags argument is positional on
        // every matching entry point (`findall` has included it since 3.11).
        for (name, ret) in [
            ("search", Type::Any),
            ("match", Type::Any),
            ("fullmatch", Type::Any),
            ("findall", Type::List),
        ] {
            let spec = function("re", name).expect(name);
            assert_eq!(
                (spec.min_args, spec.max_args, spec.ret),
                (2, 3, ret),
                "{name}"
            );
        }
        let finditer = function("re", "finditer").expect("re.finditer");
        assert_eq!((finditer.min_args, finditer.max_args), (2, 3));
        assert_eq!(finditer.params, &["pattern", "string", "flags"][..]);
        assert_eq!(finditer.ret, Type::Any);
    }
}
