//! `hashlib` stdlib module spec.

use super::super::prelude::*;

/// `hashlib`: digest constructors, PBKDF2, HMAC helpers and the UUID
/// generators the runtime implements natively.
pub static HASHLIB: ModuleSpec = ModuleSpec {
    name: "hashlib",
    functions: &[
        // `new(name, data=b'', *, usedforsecurity=True)`: the named-constructor
        // form. Keyword-dynamic so `usedforsecurity` (and future options) reach
        // the runtime, which validates the names itself.
        kw_dynamic("new", 1, 2, Type::Any, &["name", "data"]),
        // `md5(data=b'', *, usedforsecurity=True)` and the other constructors.
        // BLAKE2 additionally accepts its full parameter set, so the entries
        // are keyword-dynamic rather than a fixed keyword list.
        kw_dynamic("md5", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha1", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha224", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha256", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha384", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha512", 0, 1, Type::Any, &["data"]),
        kw_dynamic("blake2b", 0, 1, Type::Any, &["data"]),
        kw_dynamic("blake2s", 0, 1, Type::Any, &["data"]),
        // SHA-3 (FIPS 202) and the extendable-output SHAKE functions; both
        // accept the `usedforsecurity` keyword through the dynamic binder.
        kw_dynamic("sha3_224", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha3_256", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha3_384", 0, 1, Type::Any, &["data"]),
        kw_dynamic("sha3_512", 0, 1, Type::Any, &["data"]),
        kw_dynamic("shake_128", 0, 1, Type::Any, &["data"]),
        kw_dynamic("shake_256", 0, 1, Type::Any, &["data"]),
        kw(
            "pbkdf2_hmac",
            4,
            5,
            Type::Bytes,
            &["hash_name", "password", "salt", "iterations", "dklen"],
        ),
        kw("compare_digest", 2, 2, Type::Bool, &["a", "b"]),
        kw("hmac_new", 1, 3, Type::Any, &["key", "msg", "digestmod"]),
        kw(
            "hmac_digest",
            3,
            3,
            Type::Bytes,
            &["key", "msg", "digest"],
        ),
        kw("file_digest", 2, 2, Type::Any, &["fileobj", "digest"]),
        f("get_fips_mode", 0, 0, Type::Int),
        f("_is_fips_mode", 0, 0, Type::Bool),
        // CPython's pure-Python `hashlib` implementation re-exports these
        // helpers; tests call them to build constructors by name.
        f("__get_builtin_constructor", 1, 1, Type::Any),
        f("__get_openssl_constructor", 1, 1, Type::Any),
        kw("uuid1", 0, 2, Type::Bytes, &["node", "clock_seq"]),
        f("uuid4", 0, 0, Type::Bytes),
        kw("uuid5", 2, 2, Type::Bytes, &["namespace", "name"]),
        f("generate_time_safe", 0, 0, Type::Tuple),
    ],
    constants: &[
        c("algorithms_guaranteed", Type::Set),
        c("algorithms_available", Type::Set),
        c("HASH", Type::Any),
        c("HMAC", Type::Any),
        c("openssl_md_meth_names", Type::Set),
        c("UnsupportedDigestmodError", Type::Any),
    ],
};
