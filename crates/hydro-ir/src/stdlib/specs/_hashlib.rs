//! `_hashlib` stdlib module spec.

use super::super::prelude::*;

/// `_hashlib`: the OpenSSL-backed accelerator. It exposes the named
/// constructor, the `openssl_*` constructors, HMAC helpers, FIPS queries and
/// PBKDF2.
pub static _HASHLIB: ModuleSpec = ModuleSpec {
    name: "_hashlib",
    functions: &[
        kw_dynamic("new", 1, 2, Type::Any, &["name", "data"]),
        kw("hmac_new", 1, 3, Type::Any, &["key", "msg", "digestmod"]),
        kw(
            "hmac_digest",
            3,
            3,
            Type::Bytes,
            &["key", "msg", "digestmod"],
        ),
        kw("compare_digest", 2, 2, Type::Bool, &["a", "b"]),
        f("get_fips_mode", 0, 0, Type::Int),
        f("_is_fips_mode", 0, 0, Type::Bool),
        kw(
            "pbkdf2_hmac",
            4,
            5,
            Type::Bytes,
            &["hash_name", "password", "salt", "iterations", "dklen"],
        ),
        // The OpenSSL constructors accept `data` plus the keyword-only
        // `usedforsecurity` flag, so they are keyword-dynamic.
        kw_dynamic("openssl_md5", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha1", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha224", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha256", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha384", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha512", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_blake2b512", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_blake2s256", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha3_224", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha3_256", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha3_384", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_sha3_512", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_shake_128", 0, 1, Type::Any, &["data"]),
        kw_dynamic("openssl_shake_256", 0, 1, Type::Any, &["data"]),
    ],
    constants: &[
        c("HASH", Type::Any),
        c("HMAC", Type::Any),
        c("UnsupportedDigestmodError", Type::Any),
        c("openssl_md_meth_names", Type::Set),
        // `_GIL_MINSIZE`: CPython's `HASHLIB_GIL_MINSIZE`, the input length at
        // which the accelerator releases the interpreter lock while it hashes.
        c("_GIL_MINSIZE", Type::Int),
    ],
};
