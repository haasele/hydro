//! `site` stdlib module spec.

use super::super::prelude::*;

/// `site`: the importable site stub. Hydro performs no site processing, so
/// `main()` is a truthful no-op and `addsitedir` reports the limitation.
pub static SITE: ModuleSpec = ModuleSpec {
    name: "site",
    functions: &[
        kw("main", 0, 1, Type::None, &["known_paths"]),
        kw("addsitedir", 1, 2, Type::None, &["path", "known_paths"]),
        // `makepath(*paths)`: `os.path.join(*paths)` with its absolute and
        // case-normalized spellings, returned as a 2-tuple. Every site-path
        // candidate is normalized through it, so `main()`/`.pth` processing
        // compares the same strings.
        f("makepath", 1, usize::MAX, Type::Tuple),
    ],
    constants: &[
        c("ENABLE_USER_SITE", Type::Bool),
        c("USER_SITE", Type::Any),
        c("USER_BASE", Type::Any),
        c("PREFIXES", Type::List),
    ],
};
