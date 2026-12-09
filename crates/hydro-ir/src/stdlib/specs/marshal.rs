//! `marshal` stdlib module spec.

use super::super::prelude::*;

/// `marshal`: importable, but Hydro has no CPython marshal byte stream, so
/// every conversion function raises `NotImplementedError` instead of
/// fabricating a payload. `version` reports the CPython 3.14 format version.
pub static MARSHAL: ModuleSpec = ModuleSpec {
    name: "marshal",
    functions: &[
        // `dump(value, file, version=version, /, *, allow_code=True)` and
        // `dumps(value, version=version, /, *, allow_code=True)`: the
        // keyword-only `allow_code` flag travels in the extra slot.
        kw_dynamic("dump", 2, 4, Type::None, &["value", "file", "version"]),
        kw_dynamic("dumps", 1, 3, Type::Bytes, &["value", "version"]),
        // `load(file, /, *, allow_code=True)` and
        // `loads(bytes, /, *, allow_code=True)`.
        kw_dynamic("load", 1, 2, Type::Any, &[]),
        kw_dynamic("loads", 1, 2, Type::Any, &[]),
    ],
    constants: &[c("version", Type::Int)],
};
