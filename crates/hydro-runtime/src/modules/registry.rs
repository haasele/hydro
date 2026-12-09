//! Generated registry of directory-owned native modules.
//!
//! A migrated module lives in `src/modules/<dir>/` with a `module.toml`
//! manifest and a `mod.rs` that exposes `pub(crate) static DEF: ModuleDef`.
//! `build.rs` scans the manifests, emits `$OUT_DIR/module_registry.rs`
//! (the `#[path] mod` declarations plus the name table), and this file
//! includes it. Adding a module therefore touches only its own directory.
//!
//! The shared dispatchers in the parent module consult [`lookup`] before
//! their legacy match arms and call the hook when it exists. The lookup
//! follows `native_spec`'s per-thread spec cache and the alias table, so hot
//! call paths pay one hash lookup only after the spec has already resolved.

use std::collections::HashMap;
use std::sync::LazyLock;

/// Positional `module.function(...)` dispatch signature.
pub(crate) type CallFn = fn(&str, &[i64]) -> i64;
/// Keyword-capable `module.function(..., name=value)` dispatch signature.
pub(crate) type CallKwFn = fn(&str, &[i64], &[(String, i64)]) -> i64;
/// Constant/attribute materialisation signature.
pub(crate) type ConstantFn = fn(&str) -> Option<i64>;
/// Special attribute materialisation signature.
pub(crate) type GetattrFn = fn(&str) -> Option<i64>;

/// Entry points a native module can provide to the shared dispatchers.
///
/// Every hook is optional: `None` means the module has no entry point for
/// that dispatch path and the caller falls through to its legacy arms.
/// Adapter functions inside a module bridge historical signatures that differ
/// (for example a `constant` that returns `i64` instead of `Option<i64>`);
/// the meaning of the existing functions never changes.
pub(crate) struct ModuleDef {
    /// Positional `module.function(...)` dispatch (see `dispatch`).
    pub call: Option<CallFn>,
    /// Keyword-capable `module.function(..., name=value)` dispatch (see
    /// `dispatch_kw`).
    pub call_kw: Option<CallKwFn>,
    /// Constant/attribute materialisation; returns `None` when `name` is not
    /// this module's constant (see `constant_value`).
    pub constant: Option<ConstantFn>,
    /// Runtime attribute values the central spec cannot express (for example
    /// `bisect`'s alias-identity function objects). Returns `None` when
    /// `name` is not served specially (see `module_get_default_named`).
    pub getattr: Option<GetattrFn>,
}

// The generated file declares the module trees and `ENTRIES`.
include!(concat!(env!("OUT_DIR"), "/module_registry.rs"));

/// Module name to definition index, built once on first use.
static INDEX: LazyLock<HashMap<&'static str, &'static ModuleDef>> = LazyLock::new(|| {
    let mut index = HashMap::with_capacity(ENTRIES.len());
    for &(name, definition) in ENTRIES {
        index.insert(name, definition);
    }
    index
});

/// Returns the definition serving `module`, if the module is directory-owned.
pub(crate) fn lookup(module: &str) -> Option<&'static ModuleDef> {
    INDEX.get(module).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registry_name_resolves_to_a_callable_definition() {
        assert!(!ENTRIES.is_empty(), "the pilot modules must be registered");
        for &(name, definition) in ENTRIES {
            assert!(
                lookup(name).is_some(),
                "registry name `{name}` is not reachable through lookup"
            );
            assert!(
                definition.call.is_some() || definition.call_kw.is_some(),
                "registry name `{name}` has no call or call_kw entry point"
            );
        }
    }

    #[test]
    fn every_registry_name_has_a_stdlib_spec() {
        // Names served by the registry that the central `hydro_ir::stdlib`
        // spec deliberately does not declare. Empty today: every migrated
        // module has a spec entry, which is what makes imports, arity checks
        // and `sys.stdlib_module_names` agree with dispatch.
        const ALLOW_LIST: &[(&str, &str)] = &[];
        for &(name, _) in ENTRIES {
            let known = hydro_ir::stdlib::MODULES
                .iter()
                .any(|module| module.name == name);
            let allowed = ALLOW_LIST.iter().any(|&(allowed, reason)| {
                assert!(
                    !reason.is_empty(),
                    "allow-list entry `{allowed}` needs a reason"
                );
                allowed == name
            });
            assert!(
                known || allowed,
                "registry module `{name}` has no `hydro_ir::stdlib` spec; add a spec or list it \
                 in ALLOW_LIST with the reason"
            );
        }
    }

    #[test]
    fn pilots_have_no_legacy_dispatch_or_attribute_arms() {
        // The pilots are the first directory-owned modules; their legacy
        // dispatch arms in `mod.rs` were removed with the migration. The
        // implementation references are the reliable marker: after the move,
        // no code path may call `modules::<pilot>::...` directly.
        let source = include_str!("mod.rs");
        for (name, identifier) in [
            ("bisect", "bisect::"),
            ("_bisect", "bisect::"),
            ("colorsys", "colorsys::"),
            ("quopri", "quopri::"),
        ] {
            assert!(
                lookup(name).is_some(),
                "pilot module `{name}` is missing from the registry"
            );
            assert!(
                !source.contains(identifier),
                "legacy dispatch still references `{identifier}` in mod.rs; the pilot must be \
                 served only through the registry"
            );
        }
    }
}
