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
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::LazyLock;

use hydro_ir::stdlib;

// Directory modules are declared inside this module (see the generated file
// below), so their `use super::*;` resolves here. Re-exporting the parent
// namespace keeps the shared runtime bindings (`value`, `exc`, `container`,
// ...) and private helpers (`encode_int`, `missing_attribute`, ...) reachable
// from every directory exactly as they were from `modules/mod.rs`.
#[allow(unused_imports)]
use super::*;

/// Positional `module.function(...)` dispatch signature.
pub(crate) type CallFn = fn(&str, &[i64]) -> i64;
/// Keyword-capable `module.function(..., name=value)` dispatch signature.
pub(crate) type CallKwFn = fn(&str, &[i64], &[(String, i64)]) -> i64;
/// Module-aware positional dispatch signature. Modules that own several
/// import names (accelerator aliases, `select`/`selectors`, ...) use it to
/// keep the spelling-dependent behaviour of the legacy arms.
pub(crate) type CallModuleFn = fn(&str, &str, &[i64]) -> i64;
/// Module-aware keyword dispatch signature.
pub(crate) type CallKwModuleFn = fn(&str, &str, &[i64], &[(String, i64)]) -> i64;
/// Constant/attribute materialisation signature.
pub(crate) type ConstantFn = fn(&str) -> Option<i64>;
/// Module-aware constant materialisation signature.
pub(crate) type ConstantModuleFn = fn(&str, &str) -> Option<i64>;
/// Special attribute materialisation signature.
pub(crate) type GetattrFn = fn(&str) -> Option<i64>;
/// Module-aware special attribute materialisation signature.
pub(crate) type GetattrModuleFn = fn(&str, &str) -> Option<i64>;
/// Extra `ModuleSpec` table owned by a module (see `resolve_native`).
pub(crate) type FunctionSpecFn = fn(&str) -> Option<&'static stdlib::FunctionSpec>;
/// Extra names the module contributes to `vars(module)`.
pub(crate) type NamesFn = fn() -> &'static [&'static str];

/// Entry points a native module can provide to the shared dispatchers.
///
/// Every hook is optional: `None` means the module has no entry point for
/// that dispatch path and the caller falls through to its legacy arms.
/// Adapter functions inside a module bridge historical signatures that differ
/// (for example a `constant` that returns `i64` instead of `Option<i64>`);
/// the meaning of the existing functions never changes. The `*_module`
/// variants take the import spelling as well, for directories that own
/// several names with spelling-dependent behaviour. A module-aware hook wins
/// over its plain counterpart when both are set.
pub(crate) struct ModuleDef {
    /// Positional `module.function(...)` dispatch (see `dispatch`).
    pub call: Option<CallFn>,
    /// Keyword-capable `module.function(..., name=value)` dispatch (see
    /// `dispatch_kw`).
    pub call_kw: Option<CallKwFn>,
    /// Module-aware positional dispatch (see `dispatch`).
    pub call_module: Option<CallModuleFn>,
    /// Module-aware keyword dispatch (see `dispatch_kw`).
    pub call_kw_module: Option<CallKwModuleFn>,
    /// Constant/attribute materialisation; returns `None` when `name` is not
    /// this module's constant (see `constant_value`).
    pub constant: Option<ConstantFn>,
    /// Module-aware constant materialisation (see `constant_value`).
    pub constant_module: Option<ConstantModuleFn>,
    /// Runtime attribute values the central spec cannot express (for example
    /// `bisect`'s alias-identity function objects). Returns `None` when
    /// `name` is not served specially (see `module_get_default_named`).
    pub getattr: Option<GetattrFn>,
    /// Module-aware attribute materialisation (see
    /// `module_get_default_named`).
    pub getattr_module: Option<GetattrModuleFn>,
    /// Extra function/arity table consulted before the central spec (see
    /// `resolve_native`); `inspect` uses it for class methods.
    pub function_spec: Option<FunctionSpecFn>,
    /// Extra names `vars(module)` lists besides the central spec.
    pub names: Option<NamesFn>,
}

impl ModuleDef {
    /// All hooks absent; use as the struct-update base of a directory's
    /// `DEF` so a module only names the hooks it provides.
    pub(crate) const EMPTY: ModuleDef = ModuleDef {
        call: None,
        call_kw: None,
        call_module: None,
        call_kw_module: None,
        constant: None,
        constant_module: None,
        getattr: None,
        getattr_module: None,
        function_spec: None,
        names: None,
    };
}

// The generated file declares the module trees and `ENTRIES`.
include!(concat!(env!("OUT_DIR"), "/module_registry.rs"));

/// Small non-cryptographic hasher for the fixed module-name table. Native
/// calls perform this lookup per invocation; the keys come from the runtime's
/// own module spellings, not attacker-controlled bytes, so SipHash's cost buys
/// nothing here.
#[derive(Default)]
struct RegistryHasher(u64);

impl Hasher for RegistryHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut hash = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = hash;
    }
}

type RegistryMap = HashMap<&'static str, &'static ModuleDef, BuildHasherDefault<RegistryHasher>>;

/// Module name to definition index, built once on first use.
static INDEX: LazyLock<RegistryMap> = LazyLock::new(|| {
    let mut index = HashMap::with_capacity_and_hasher(
        ENTRIES.len(),
        BuildHasherDefault::<RegistryHasher>::default(),
    );
    for &(name, definition) in ENTRIES {
        index.insert(name, definition);
    }
    index
});

/// Returns the definition serving `module`, if the module is directory-owned.
pub(crate) fn lookup(module: &str) -> Option<&'static ModuleDef> {
    INDEX.get(module).copied()
}

/// Returns the registered spelling of a directory-owned module.
///
/// Directory modules normally also have a central `ModuleSpec`, so the spec
/// table supplies the interned name for dispatch results. A fallback-only
/// module (`subprocess`, whose Python-visible provider is the vendored source)
/// has no spec; this returns its `module.toml` name instead.
pub(crate) fn canonical_name(module: &str) -> Option<&'static str> {
    ENTRIES
        .iter()
        .find(|(name, _)| *name == module)
        .map(|&(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registry_name_resolves_to_a_definition_with_an_entry_point() {
        assert!(
            !ENTRIES.is_empty(),
            "the migrated modules must be registered"
        );
        for &(name, definition) in ENTRIES {
            assert!(
                lookup(name).is_some(),
                "registry name `{name}` is not reachable through lookup"
            );
            let entry_point = definition.call.is_some()
                || definition.call_kw.is_some()
                || definition.call_module.is_some()
                || definition.call_kw_module.is_some()
                || definition.constant.is_some()
                || definition.constant_module.is_some()
                || definition.getattr.is_some()
                || definition.getattr_module.is_some()
                || definition.function_spec.is_some()
                || definition.names.is_some();
            assert!(
                entry_point,
                "registry name `{name}` has no dispatch or attribute entry point"
            );
        }
    }

    #[test]
    fn every_registry_name_has_a_stdlib_spec() {
        // Names served by the registry that the central `hydro_ir::stdlib`
        // spec deliberately does not declare.
        const ALLOW_LIST: &[(&str, &str)] = &[
            (
                "weakref",
                "CPython's `weakref` is pure Python over the native `_weakref` accelerator; \
                 Hydro serves the whole surface from one native implementation",
            ),
            (
                "pyexpat.errors",
                "CPython exposes `pyexpat.errors` as a package attribute, not an importable \
                 spec module",
            ),
            (
                "pyexpat.model",
                "CPython exposes `pyexpat.model` as a package attribute, not an importable \
                 spec module",
            ),
            (
                "bz2",
                "CPython's `bz2` is a pure-Python wrapper over the native `_bz2` accelerator; \
                 Hydro serves the wrapper surface from the same native implementation",
            ),
            (
                "lzma",
                "CPython's `lzma` is a pure-Python wrapper over the native `_lzma` accelerator; \
                 Hydro serves the wrapper surface from the same native implementation",
            ),
            (
                "curses",
                "CPython's `curses` is a pure-Python wrapper over the native `_curses` accelerator; \
                 Hydro serves the wrapper surface from the same native implementation",
            ),
            (
                "signal",
                "CPython's `signal` is a pure-Python wrapper over the native `_signal` accelerator; \
                 Hydro serves the wrapper surface from the same native implementation",
            ),
            (
                "subprocess",
                "CPython's `subprocess` is pure Python over the native `_posixsubprocess`; Hydro \
                 compiles the vendored source instead of exposing a native spec, and this \
                 directory keeps the internal native fallback and its unit tests",
            ),
        ];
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
    fn every_module_directory_has_a_manifest_and_def() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/modules");
        let mut directories = 0;
        for entry in std::fs::read_dir(&root).expect("modules directory") {
            let entry = entry.expect("modules entry");
            let path = entry.path();
            if path.is_dir() {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .expect("UTF-8 module directory");
                // `helpers/` holds shared engines, not a registry module; it
                // deliberately has no manifest or DEF.
                if name == "helpers" {
                    continue;
                }
                directories += 1;
                let manifest = path.join("module.toml");
                assert!(
                    manifest.is_file(),
                    "module directory `{name}` has no module.toml"
                );
                let source = std::fs::read_to_string(path.join("mod.rs"))
                    .unwrap_or_else(|error| panic!("module `{name}` has no mod.rs: {error}"));
                assert!(
                    source.contains("use super::ModuleDef;"),
                    "module `{name}` does not import ModuleDef from the registry"
                );
                assert!(
                    source.contains("DEF: ModuleDef"),
                    "module `{name}` does not declare DEF: ModuleDef"
                );
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .expect("UTF-8 module file");
                assert!(
                    matches!(
                        name,
                        "mod.rs" | "registry.rs" | "extension.rs" | "unittest_assertions.rs"
                    ),
                    "native module file `{name}` was not migrated into its own directory"
                );
            }
        }
        assert!(
            directories >= 80,
            "expected the migrated module directories, found {directories}"
        );
    }

    #[test]
    fn every_registry_name_is_served_by_one_directory() {
        let mut seen = std::collections::HashSet::with_capacity(ENTRIES.len());
        for &(name, _) in ENTRIES {
            assert!(seen.insert(name), "module name `{name}` is served twice");
        }
        assert_eq!(seen.len(), ENTRIES.len());
        assert_eq!(INDEX.len(), ENTRIES.len());
    }

    /// Returns the source of one top-level function, up to the next one.
    fn function_source<'a>(source: &'a str, name: &str) -> &'a str {
        let marker = format!("fn {name}(");
        let start = source
            .find(&marker)
            .unwrap_or_else(|| panic!("function `{name}` not found in mod.rs"));
        let rest = &source[start + marker.len()..];
        let end = rest
            .find("\nfn ")
            .into_iter()
            .chain(rest.find("\npub(crate) fn "))
            .min()
            .unwrap_or(rest.len());
        &source[start..start + marker.len() + end]
    }

    #[test]
    fn no_registry_name_appears_in_a_legacy_dispatcher() {
        // Every migrated module is reached through `registry::lookup`; the
        // dispatchers must not carry a per-module string arm for it anymore.
        let source = include_str!("mod.rs");
        let functions = [
            "dispatch",
            "dispatch_kw",
            "constant_value",
            "module_get_default_named",
        ];
        let bodies: Vec<(&str, &str)> = functions
            .iter()
            .map(|name| (*name, function_source(source, name)))
            .collect();
        for &(name, _) in ENTRIES {
            let needle = format!("\"{name}\"");
            for (function, body) in &bodies {
                assert!(
                    !body.contains(&needle),
                    "legacy arm for `{name}` remains in `{function}`; it must be served only                      through the registry"
                );
            }
        }
    }
}
