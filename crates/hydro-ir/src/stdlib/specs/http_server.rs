//! `http.server` stdlib module spec.

use super::super::prelude::*;

/// `http.server`: the classes `pydoc.serve` builds on.
///
/// Hydro's `http` module is the native server, so the standard-library
/// `http/server.py` package cannot be linked underneath it. The nested native
/// module exposes real class values with the protocol methods the standard
/// library uses: `BaseHTTPRequestHandler` (request parsing, `do_<METHOD>`
/// dispatch, status/header emission through `wfile`) and `HTTPServer`
/// (`socket.create_server` binding, accept loop, close), plus
/// `ThreadingHTTPServer` with CPython's `daemon_threads = True`.
pub static HTTP_SERVER: ModuleSpec = ModuleSpec {
    name: "http.server",
    functions: &[],
    constants: &[
        c("BaseHTTPRequestHandler", Type::Any),
        c("HTTPServer", Type::Any),
        c("ThreadingHTTPServer", Type::Any),
        c("HTTPSServer", Type::Any),
        c("SimpleHTTPRequestHandler", Type::Any),
        c("CGIHTTPRequestHandler", Type::Any),
    ],
};
