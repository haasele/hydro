//! `pathlib` stdlib module spec.

use super::super::prelude::*;

pub static PATHLIB: ModuleSpec = ModuleSpec {
    name: "pathlib",
    functions: &[
        // `Path(*pathsegments)`: CPython joins every segment, resetting on an
        // absolute one (`Path('/a', '/b') == '/b'`).
        kw("Path", 0, usize::MAX, Type::Any, &["path"]),
        f("cwd", 0, 0, Type::Any),
        f("home", 0, 0, Type::Any),
    ],
    constants: &[
        // The pure-path class family. Pydantic 2.14 looks every one of these
        // up by identity (its `_handlers`/`_generic_handlers` tables) and may
        // instantiate them as `os.PathLike` constructors, so they are class
        // values rather than module functions. `Path` itself stays a function:
        // it is the concrete, filesystem-capable constructor.
        c("PurePath", Type::Any),
        c("PosixPath", Type::Any),
        c("WindowsPath", Type::Any),
        c("PurePosixPath", Type::Any),
        c("PureWindowsPath", Type::Any),
    ],
};
