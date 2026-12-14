//! `http` stdlib module spec.

use super::super::prelude::*;

/// `http`: native HTTP/1.1 server used by the benchmark app.
///
/// `serve(port, routes, handler, max_connections)` binds a listener and blocks
/// for the process lifetime. `routes` is a `dict[str, bytes]` keyed by
/// `"METHOD /path"`; a matching request is answered from native memory without
/// a Python call. Every other request is passed to `handler(method, path, body)`,
/// which must return the complete response bytes. Parameter names are
/// declared so the usual keyword spelling (`http.serve(port=..., ...)`)
/// lowers to the same positional native call.
pub static HTTP: ModuleSpec = ModuleSpec {
    name: "http",
    functions: &[kw(
        "serve",
        4,
        4,
        Type::None,
        &["port", "routes", "handler", "max_connections"],
    )],
    constants: &[
        c("HTTPStatus", Type::Any),
        // Nested native submodules exposed as module values.
        c("client", Type::Any),
        // `http.cookies` is the CPython pure-Python module linked as source
        // (see the frontend's native-package source hook): the name is listed
        // here so `from http import cookies` lowers, while the runtime resolves
        // the attribute to the compiled unit. There is deliberately no native
        // `http.cookies` spec: one would shadow the source implementation with
        // class placeholders that have no cookie parsing behind them.
        c("cookies", Type::Any),
        // `http.cookiejar` is the CPython pure-Python module linked as source
        // through the same native-package hook as `http.cookies`.
        c("cookiejar", Type::Any),
        // `from http import server` imports the submodule on demand. The
        // native runtime only binds the loaded module value, so the constant
        // does not fabricate an attribute before the submodule is imported.
        c("server", Type::Any),
    ],
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn http_source_submodules_are_linked_not_native() {
        // `http.cookies` and `http.cookiejar` are CPython pure modules compiled
        // from `Lib/http/*.py`; native specs of the same names would shadow
        // them with class placeholders. The parent still declares the
        // attributes so `from http import cookies` / attribute access lowers.
        for name in ["http.cookies", "http.cookiejar"] {
            assert!(
                module(name).is_none(),
                "{name} must resolve to its Python source, not a native spec"
            );
            let attr = name.strip_prefix("http.").expect("submodule");
            assert_eq!(constant("http", attr).unwrap().ty, Type::Any, "{name}");
        }
        assert_eq!(function("http", "serve").unwrap().max_args, 4);
    }
}
