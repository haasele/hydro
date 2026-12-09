//! `_testbuffer` stdlib module spec.

use super::super::prelude::*;

/// `_testbuffer`: the PEP 3118 test support module.
///
/// `ndarray`/`Py_buffer` are class constants (so `isinstance` sees the cached
/// class); their method bodies are supplemental native members.
pub static _TESTBUFFER: ModuleSpec = ModuleSpec {
    name: "_testbuffer",
    functions: &[
        f("getbuffer", 1, 2, Type::Any),
        f("releasebuffer", 1, 1, Type::None),
        f("get_pointer", 2, 2, Type::Any),
        f("get_sizeof_void_p", 0, 0, Type::Int),
        f("slice_indices", 2, 2, Type::Tuple),
        f("get_contiguous", 3, 3, Type::Bytes),
        f("py_buffer_to_contiguous", 3, 3, Type::Bytes),
        f("is_contiguous", 2, 2, Type::Bool),
        f("cmp_contig", 2, 2, Type::Bool),
    ],
    constants: &[
        c("ndarray", Type::Any),
        c("Py_buffer", Type::Any),
        c("ND_MAX_NDIM", Type::Int),
        c("ND_VAREXPORT", Type::Int),
        c("ND_WRITABLE", Type::Int),
        c("ND_FORTRAN", Type::Int),
        c("ND_SCALAR", Type::Int),
        c("ND_PIL", Type::Int),
        c("ND_REDIRECT", Type::Int),
        c("ND_GETBUF_FAIL", Type::Int),
        c("ND_GETBUF_UNDEFINED", Type::Int),
        c("PyBUF_SIMPLE", Type::Int),
        c("PyBUF_WRITABLE", Type::Int),
        c("PyBUF_FORMAT", Type::Int),
        c("PyBUF_ND", Type::Int),
        c("PyBUF_STRIDES", Type::Int),
        c("PyBUF_INDIRECT", Type::Int),
        c("PyBUF_C_CONTIGUOUS", Type::Int),
        c("PyBUF_F_CONTIGUOUS", Type::Int),
        c("PyBUF_ANY_CONTIGUOUS", Type::Int),
        c("PyBUF_FULL", Type::Int),
        c("PyBUF_FULL_RO", Type::Int),
        c("PyBUF_RECORDS", Type::Int),
        c("PyBUF_RECORDS_RO", Type::Int),
        c("PyBUF_STRIDED", Type::Int),
        c("PyBUF_STRIDED_RO", Type::Int),
        c("PyBUF_CONTIG", Type::Int),
        c("PyBUF_CONTIG_RO", Type::Int),
        c("PyBUF_READ", Type::Int),
        c("PyBUF_WRITE", Type::Int),
        c("BUFFER_MAX_SIZE", Type::Int),
    ],
};
