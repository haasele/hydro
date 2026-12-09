//! `ssl` stdlib module spec.

use super::super::prelude::*;

/// `ssl`: client-side TLS backed by `rustls` and the Mozilla root store.
///
/// Server-side TLS is intentionally not exposed: `SSLContext(
/// PROTOCOL_TLS_SERVER)` can be constructed but `wrap_socket` reports that the
/// mode is unsupported instead of pretending to serve.
pub(crate) static SSL_FUNCTIONS: [FunctionSpec; 9] = [
        kw_dynamic("SSLContext", 0, 1, Type::Any, &[]),
        kw_dynamic("create_default_context", 0, 4, Type::Any, &[]),
        kw_dynamic("wrap_socket", 0, 2, Type::Any, &[]),
        f("_ssl_context_wrap_socket", 2, 3, Type::Any),
        f("_ssl_context_load_verify_locations", 1, 4, Type::Any),
        f("_ssl_context_load_cert_chain", 2, 4, Type::Any),
        // The private context factories `urllib.request`/`http.client` use:
        // `_create_stdlib_context`/`_create_unverified_context` accept the
        // `SSLContext` keyword set, `_create_default_https_context` the
        // `create_default_context` options.
        kw_dynamic("_create_stdlib_context", 0, 9, Type::Any, &[]),
        kw_dynamic("_create_unverified_context", 0, 9, Type::Any, &[]),
        kw_dynamic("_create_default_https_context", 0, 4, Type::Any, &[]),
];

pub(crate) static SSL_CONSTANTS: [ConstantSpec; 44] = [
        // `ssl.Purpose` (the `SERVER_AUTH`/`CLIENT_AUTH` namespace) and the
        // `SSLSocket` class value.
        c("Purpose", Type::Any),
        c("SSLSocket", Type::Any),
        // The TLS exception hierarchy (`SSLError` is the base; the rest are
        // its documented subclasses) and the context/BIO class values.
        c("CertificateError", Type::Any),
        c("SSLZeroReturnError", Type::Any),
        c("SSLWantReadError", Type::Any),
        c("SSLWantWriteError", Type::Any),
        c("SSLSyscallError", Type::Any),
        c("SSLEOFError", Type::Any),
        c("SSLObject", Type::Any),
        c("MemoryBIO", Type::Any),
        // The IntEnum classes (`ssl.VerifyMode`, `ssl.VerifyFlags`,
        // `ssl.Options`) and the `Purpose` flags namespace.
        c("VerifyMode", Type::Any),
        c("VerifyFlags", Type::Any),
        c("Options", Type::Any),
        c("CERT_NONE", Type::Int),
        c("CERT_OPTIONAL", Type::Int),
        c("CERT_REQUIRED", Type::Int),
        c("PROTOCOL_TLS", Type::Int),
        c("PROTOCOL_TLS_CLIENT", Type::Int),
        c("PROTOCOL_TLS_SERVER", Type::Int),
        c("PROTOCOL_TLSv1_2", Type::Int),
        c("OP_ALL", Type::Int),
        c("HAS_SNI", Type::Bool),
        c("HAS_TLSv1_3", Type::Bool),
        c("SSLError", Type::Any),
        c("OPENSSL_VERSION", Type::Str),
        // The rustls-backed build reports the OpenSSL compatibility surface it
        // implements: version numbers are zeroed, the feature flags describe
        // the protocol/extension support, and the `OP_*` bits are the values
        // `SSLContext.options` reads.
        c("OPENSSL_VERSION_INFO", Type::Tuple),
        c("OPENSSL_VERSION_NUMBER", Type::Int),
        c("HAS_ECDH", Type::Bool),
        c("HAS_PHA", Type::Bool),
        c("HAS_TLSv1_2", Type::Bool),
        c("OP_CIPHER_SERVER_PREFERENCE", Type::Int),
        c("OP_SINGLE_DH_USE", Type::Int),
        c("OP_SINGLE_ECDH_USE", Type::Int),
        c("OP_NO_COMPRESSION", Type::Int),
        c("OP_NO_SSLv2", Type::Int),
        c("OP_NO_SSLv3", Type::Int),
        c("OP_NO_TLSv1", Type::Int),
        c("OP_NO_TLSv1_1", Type::Int),
        c("OP_NO_TLSv1_2", Type::Int),
        c("OP_NO_TLSv1_3", Type::Int),
        // Deprecated protocol spellings the runtime maps onto `PROTOCOL_TLS`.
        c("PROTOCOL_SSLv23", Type::Int),
        c("PROTOCOL_TLSv1", Type::Int),
        c("PROTOCOL_TLSv1_1", Type::Int),
        // `SSLCertVerificationError` is a real exception-class value (also
        // exported as `ssl.CertificateError`).
        c("SSLCertVerificationError", Type::Any),
];

pub static SSL: ModuleSpec = ModuleSpec {
    name: "ssl",
    functions: &SSL_FUNCTIONS,
    constants: &SSL_CONSTANTS,
};
