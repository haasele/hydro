//! `shutil` stdlib module spec.

use super::super::prelude::*;

/// `shutil`: high-level file operations.
pub static SHUTIL: ModuleSpec = ModuleSpec {
    name: "shutil",
    functions: &[
        // Returns the resolved executable path, or `None` when not found.
        kw("which", 1, 3, Type::Any, &["cmd", "mode", "path"]),
        kw("get_terminal_size", 0, 1, Type::Any, &["fallback"]),
        // `disk_usage(path)`: the `(total, used, free)` usage namedtuple.
        f("disk_usage", 1, 1, Type::Any),
        kw("copyfile", 2, 2, Type::Str, &["src", "dst"]),
        // Streams between file-like objects; the buffer size defaults to
        // shutil's 256 KiB (`length=0`).
        kw("copyfileobj", 2, 3, Type::None, &["fsrc", "fdst", "length"]),
        kw("copy", 2, 2, Type::Str, &["src", "dst"]),
        kw("copy2", 2, 2, Type::Str, &["src", "dst"]),
        kw("rmtree", 1, 2, Type::None, &["path", "ignore_errors"]),
        kw("move", 2, 2, Type::Str, &["src", "dst"]),
        f("copymode", 2, 2, Type::None),
        kw(
            "copystat",
            2,
            3,
            Type::None,
            &["src", "dst", "follow_symlinks"],
        ),
    ],
    constants: &[],
};
