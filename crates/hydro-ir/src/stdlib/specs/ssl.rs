//! `ssl` stdlib module spec.

use super::super::prelude::*;

/// `ssl`: client and server TLS backed by `rustls` and the Mozilla root store.
///
/// `PROTOCOL_TLS_CLIENT` verifies the peer; `PROTOCOL_TLS_SERVER` serves with
/// the certificate chain and key loaded through `load_cert_chain()`. The
/// module-level `ssl.wrap_socket` was removed in CPython 3.14 and is therefore
/// absent; callers use `SSLContext.wrap_socket`.
pub(crate) static SSL_FUNCTIONS: [FunctionSpec; 11] = [
        kw_dynamic("SSLContext", 0, 1, Type::Any, &[]),
        kw_dynamic("create_default_context", 0, 4, Type::Any, &[]),
        // The method form also accepts CPython's handshake keywords
        // (`do_handshake_on_connect`, `suppress_ragged_eofs`, `session`),
        // which the runtime binds and then ignores because `wrap_socket`
        // completes the handshake itself.
        f("_ssl_context_wrap_socket", 2, 8, Type::Any),
        f("_ssl_context_load_verify_locations", 1, 4, Type::Any),
        f("_ssl_context_load_cert_chain", 2, 4, Type::Any),
        f("_ssl_context_set_ciphers", 2, 2, Type::Any),
        // `get_default_verify_paths()`: the platform CA search paths as a
        // named tuple; `RAND_bytes(n)` returns `n` cryptographically random
        // bytes.
        f("get_default_verify_paths", 0, 0, Type::Any),
        f("RAND_bytes", 1, 1, Type::Bytes),
        // The private context factories `urllib.request`/`http.client` use:
        // `_create_stdlib_context`/`_create_unverified_context` accept the
        // `SSLContext` keyword set, `_create_default_https_context` the
        // `create_default_context` options.
        kw_dynamic("_create_stdlib_context", 0, 9, Type::Any, &[]),
        kw_dynamic("_create_unverified_context", 0, 9, Type::Any, &[]),
        kw_dynamic("_create_default_https_context", 0, 4, Type::Any, &[]),
];

pub(crate) static SSL_CONSTANTS: [ConstantSpec; 63] = [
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
        // `ssl.Options`, `ssl.TLSVersion`) and the `Purpose` flags namespace.
        c("VerifyMode", Type::Any),
        c("VerifyFlags", Type::Any),
        c("Options", Type::Any),
        // `ssl.TLSVersion`: the protocol-version IntEnum (`MINIMUM_SUPPORTED`,
        // `SSLv3`, `TLSv1`, `TLSv1_1`, `TLSv1_2`, `TLSv1_3`,
        // `MAXIMUM_SUPPORTED`).
        c("TLSVersion", Type::Any),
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
        // The names the C module `_ssl` defines for `ssl.py` to import. The
        // alias shares this table so class/value identity holds for both
        // spellings; CPython's `ssl` re-exports `_SSLContext`, `SSLSession`
        // and the `PROTO_*` numbers through `ssl.py`'s own imports.
        //
        // `_TLSContentType`/`_TLSMessageType`/`_TLSAlertType`: the record-layer
        // and handshake IntEnums `SSLContext._msg_callback` reports.
        c("_TLSContentType", Type::Any),
        c("_TLSMessageType", Type::Any),
        c("_TLSAlertType", Type::Any),
        // `ssl._PROTOCOL_NAMES`: the `_SSLMethod` member mapping the runtime
        // publishes for the pure-Python `ssl` wrapper.
        c("_PROTOCOL_NAMES", Type::Any),
        // `_SSLContext`/`_SSLSocket`: the C-level classes `ssl` subclasses.
        c("_SSLContext", Type::Any),
        c("_SSLSocket", Type::Any),
        // `Certificate`/`SSLSession`: the library-created types; a program
        // cannot construct them.
        c("Certificate", Type::Any),
        c("SSLSession", Type::Any),
        // `Certificate.public_bytes` encodings.
        c("ENCODING_PEM", Type::Int),
        c("ENCODING_DER", Type::Int),
        // The `TLSVersion` numbers, which `ssl.TLSVersion` is built from.
        c("PROTO_MINIMUM_SUPPORTED", Type::Int),
        c("PROTO_SSLv3", Type::Int),
        c("PROTO_TLSv1", Type::Int),
        c("PROTO_TLSv1_1", Type::Int),
        c("PROTO_TLSv1_2", Type::Int),
        c("PROTO_TLSv1_3", Type::Int),
        c("PROTO_MAXIMUM_SUPPORTED", Type::Int),
        // The TLS alert code the secure-channel tests look up.
        c("ALERT_DESCRIPTION_HANDSHAKE_FAILURE", Type::Int),
];

pub static SSL: ModuleSpec = ModuleSpec {
    name: "ssl",
    functions: &SSL_FUNCTIONS,
    constants: &SSL_CONSTANTS,
};
