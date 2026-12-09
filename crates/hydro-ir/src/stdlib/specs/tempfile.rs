//! `tempfile` stdlib module spec.

use super::super::prelude::*;

/// `tempfile`: temporary files and directories.
///
/// `TemporaryDirectory` returns a native object exposing `name`; the
/// `_tempdir_*` entries are its internal context-manager methods.
pub static TMPFILE: ModuleSpec = ModuleSpec {
    name: "tempfile",
    functions: &[
        f("gettempdir", 0, 0, Type::Str),
        f("gettempdirb", 0, 0, Type::Bytes),
        f("gettempprefix", 0, 0, Type::Str),
        f("gettempprefixb", 0, 0, Type::Bytes),
        f("_infer_return_type", 0, 16, Type::Any),
        f("_candidate_tempdir_list", 0, 0, Type::List),
        kw("_get_default_tempdir", 0, 1, Type::Str, &["dirlist"]),
        f("_get_candidate_names", 0, 0, Type::Any),
        f("_mkstemp_inner", 5, 5, Type::Tuple),
        kw(
            "TemporaryFile",
            0,
            8,
            Type::Any,
            &[
                "mode",
                "buffering",
                "encoding",
                "newline",
                "suffix",
                "prefix",
                "dir",
                "errors",
            ],
        ),
        // `mktemp(suffix='', prefix='tmp', dir=None)`: CPython's
        // deprecated insecure name generator.
        kw("mktemp", 0, 3, Type::Str, &["suffix", "prefix", "dir"]),
        kw("mkdtemp", 0, 3, Type::Str, &["suffix", "prefix", "dir"]),
        // `mkstemp(suffix=None, prefix=None, dir=None, text=False)`: an open
        // descriptor plus the path.
        kw(
            "mkstemp",
            0,
            4,
            Type::Tuple,
            &["suffix", "prefix", "dir", "text"],
        ),
        kw(
            "TemporaryDirectory",
            0,
            5,
            Type::Any,
            &["suffix", "prefix", "dir", "ignore_cleanup_errors", "delete"],
        ),
        f("_tempdir_enter", 1, 1, Type::Str),
        f("_tempdir_exit", 4, 4, Type::None),
        f("_tempdir_cleanup", 1, 1, Type::None),
        // `NamedTemporaryFile(mode='w+b', buffering=-1, encoding=None,
        // newline=None, suffix=None, prefix=None, dir=None, delete=True, *,
        // errors=None, delete_on_close=True)`: the file object is deleted when
        // it is closed (`delete_on_close`) or when the final reference goes
        // away (`delete`).
        kw(
            "NamedTemporaryFile",
            0,
            10,
            Type::Any,
            &[
                "mode",
                "buffering",
                "encoding",
                "newline",
                "suffix",
                "prefix",
                "dir",
                "delete",
                "errors",
                "delete_on_close",
            ],
        ),
    ],
    constants: &[
        c("SpooledTemporaryFile", Type::Any),
        c("_RandomNameSequence", Type::Any),
        c("TMP_MAX", Type::Int),
        c("template", Type::Str),
        c("tempdir", Type::Any),
        c("_bin_openflags", Type::Int),
        c("_text_openflags", Type::Int),
        c("_O_TMPFILE_WORKS", Type::Bool),
        c("_rmtree_use_dir_fd", Type::Bool),
        // `tempfile._TemporaryFileWrapper`: the class `NamedTemporaryFile`
        // returns; tests use it as an `isinstance` target.
        c("_TemporaryFileWrapper", Type::Any),
        // Native module source path; tests inspect it.
        c("__file__", Type::Str),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn tempfile_named_temporary_file_accepts_delete_on_close() {
        // `NamedTemporaryFile(mode, buffering, encoding, newline, suffix,
        // prefix, dir, delete, *, errors, delete_on_close)`: the full keyword
        // set `pdb.attach` uses.
        let spec = function("tempfile", "NamedTemporaryFile").expect("NamedTemporaryFile");
        assert_eq!((spec.min_args, spec.max_args, spec.ret), (0, 10, Type::Any));
        assert_eq!(
            spec.params,
            &[
                "mode",
                "buffering",
                "encoding",
                "newline",
                "suffix",
                "prefix",
                "dir",
                "delete",
                "errors",
                "delete_on_close",
            ][..]
        );
        assert!(!spec.dynamic_keywords);
    }
}
