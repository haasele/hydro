//! Build script for the Hydro runtime.
//!
//! Compiles `src/capi/parse.c`, which provides the single variadic CPython
//! entry point (`PyArg_ParseTuple`) that cannot be expressed in stable Rust.
//! The file includes no CPython headers: it only needs `<stdarg.h>` and
//! `<stddef.h>` and forwards each conversion to a Rust accessor.
//!
//! It also generates `$OUT_DIR/module_registry.rs`: the `#[path] mod`
//! declarations and the name table for every native module that owns a
//! `src/modules/<dir>/module.toml` manifest. `src/modules/registry.rs`
//! includes the generated file, so adding or moving a module never edits a
//! shared dispatch file.
//!
//! `dlopen` lives in libc on modern glibc; link `libdl` explicitly on Linux so
//! older toolchains resolve it as well.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/capi/parse.c");

    generate_module_registry()?;

    cc::Build::new()
        .file("src/capi/parse.c")
        .warnings(true)
        .compile("hydro_capi_parse");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-lib=dl");
        // Integration tests load the C fixture with `dlopen`; the extension's
        // undefined `Py*` symbols must resolve against the test binary, so its
        // symbols have to be in the dynamic symbol table.
        println!("cargo:rustc-link-arg-tests=-Wl,--export-dynamic");
    }
    Ok(())
}

/// One parsed `module.toml`. The build script does not need the origin (it
/// only accepts `rust`), but it keeps the official test names for the
/// generated provenance comment and validates them while parsing.
struct Manifest {
    names: Vec<String>,
    official_tests: Vec<String>,
}

/// Scans `src/modules/*/module.toml` and writes the generated registry.
///
/// The parser is deliberately tiny and strict: one `key = value` per line,
/// three allowed keys, no sections, no multi-line arrays, and `#` starts a
/// comment. A malformed or incomplete manifest fails the build with the file
/// and line in the message; a duplicate module name fails with both owners.
fn generate_module_registry() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").ok_or("build script runs under Cargo")?,
    );
    let out_dir =
        PathBuf::from(std::env::var_os("OUT_DIR").ok_or("build script runs under Cargo")?);
    let modules_dir = manifest_dir.join("src/modules");
    println!("cargo:rerun-if-changed={}", modules_dir.display());

    // Directory order is filesystem-defined; sort so the generated file is
    // byte-identical across builds and machines.
    let read_dir = fs::read_dir(&modules_dir)
        .map_err(|error| format!("cannot read {}: {error}", modules_dir.display()))?;
    let mut directories: Vec<PathBuf> = read_dir
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| format!("cannot list {}: {error}", modules_dir.display()))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|path| path.join("module.toml").is_file())
        .collect();
    directories.sort();

    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    let mut declarations = String::new();
    let mut entries = String::new();
    for directory in &directories {
        let directory_name = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "module directory {} has a non-UTF-8 name",
                    directory.display()
                )
            })?;
        if !is_identifier(directory_name) {
            return Err(format!(
                "module directory `{directory_name}` is not a valid Rust identifier; \
                 name the directory like a module (`zz_example`)"
            )
            .into());
        }
        let manifest_path = directory.join("module.toml");
        println!("cargo:rerun-if-changed={}", manifest_path.display());
        let manifest_source = fs::read_to_string(&manifest_path)
            .map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
        let manifest = parse_manifest(&manifest_path, &manifest_source)?;

        let module_path = directory.join("mod.rs");
        println!("cargo:rerun-if-changed={}", module_path.display());
        let module_source = fs::read_to_string(&module_path).map_err(|error| {
            format!(
                "module `{directory_name}` has {} but no readable mod.rs: {error}",
                manifest_path.display()
            )
        })?;
        if !module_source.contains("DEF: ModuleDef") {
            return Err(format!(
                "module `{directory_name}`: {} must declare `pub(crate) static DEF: ModuleDef`",
                module_path.display()
            )
            .into());
        }

        declarations.push_str(&format!(
            "#[path = {:?}]\npub(crate) mod {directory_name};\n",
            module_path.to_string_lossy().replace('\\', "/"),
        ));
        entries.push_str(&format!(
            "    // {directory_name} (official tests: {})\n",
            if manifest.official_tests.is_empty() {
                "none".to_string()
            } else {
                manifest.official_tests.join(", ")
            },
        ));
        for name in &manifest.names {
            if let Some(owner) = owners.insert(name.clone(), directory_name.to_string()) {
                return Err(format!(
                    "module name `{name}` is declared by both `{owner}` and `{directory_name}`; \
                     each name may belong to only one module directory"
                )
                .into());
            }
            entries.push_str(&format!("    ({name:?}, &{directory_name}::DEF),\n"));
        }
    }

    let generated = format!(
        "// Generated by build.rs from src/modules/*/module.toml; do not edit.\n\
         {declarations}\n\
         pub(crate) static ENTRIES: &[(&str, &ModuleDef)] = &[\n{entries}];\n"
    );
    let output = out_dir.join("module_registry.rs");
    fs::write(&output, generated)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    Ok(())
}

fn parse_manifest(path: &Path, source: &str) -> Result<Manifest, Box<dyn std::error::Error>> {
    let mut names: Option<Vec<String>> = None;
    let mut origin: Option<String> = None;
    let mut official_tests: Option<Vec<String>> = None;
    for (offset, raw) in source.lines().enumerate() {
        let line_number = offset + 1;
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "{}:{line_number}: expected `key = value`; got `{line}`",
                path.display()
            )
            .into());
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "names" => {
                if names.is_some() {
                    return Err(
                        format!("{}:{line_number}: duplicate `names` key", path.display()).into(),
                    );
                }
                let parsed = parse_string_list(path, line_number, value)?;
                for name in &parsed {
                    if !is_module_name(name) {
                        return Err(format!(
                            "{}:{line_number}: `names` entry {name:?} is not a module name \
                             (letters, digits, `_` and `.` only)",
                            path.display()
                        )
                        .into());
                    }
                }
                names = Some(parsed);
            }
            "origin" => {
                if origin.is_some() {
                    return Err(format!(
                        "{}:{line_number}: duplicate `origin` key",
                        path.display()
                    )
                    .into());
                }
                origin = Some(parse_string(path, line_number, value)?);
            }
            "official_tests" => {
                if official_tests.is_some() {
                    return Err(format!(
                        "{}:{line_number}: duplicate `official_tests` key",
                        path.display()
                    )
                    .into());
                }
                let parsed = parse_string_list(path, line_number, value)?;
                for test in &parsed {
                    if !is_test_name(test) {
                        return Err(format!(
                            "{}:{line_number}: `official_tests` entry {test:?} is not a CPython \
                             test name (`test_<name>`)",
                            path.display()
                        )
                        .into());
                    }
                }
                official_tests = Some(parsed);
            }
            other => {
                return Err(format!(
                    "{}:{line_number}: unknown key `{other}`; `module.toml` understands exactly \
                     `names`, `origin` and `official_tests`",
                    path.display()
                )
                .into());
            }
        }
    }
    let names = names.ok_or_else(|| {
        format!(
            "{}: missing required `names` key (the module names this directory serves)",
            path.display()
        )
    })?;
    if names.is_empty() {
        return Err(format!(
            "{}: `names` must list at least one module name",
            path.display()
        )
        .into());
    }
    let origin = origin.ok_or_else(|| {
        format!(
            "{}: missing required `origin` key (must be \"rust\")",
            path.display()
        )
    })?;
    if origin != "rust" {
        return Err(format!(
            "{}: `origin` must be \"rust\" (got {origin:?}); Rust module directories are the \
             only supported origin",
            path.display()
        )
        .into());
    }
    Ok(Manifest {
        names,
        official_tests: official_tests.unwrap_or_default(),
    })
}

/// Parses `["a", "b"]`; empty lists are allowed, nested lists are not.
fn parse_string_list(
    path: &Path,
    line: usize,
    text: &str,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let Some(inner) = text
        .strip_prefix('[')
        .and_then(|text| text.strip_suffix(']'))
    else {
        return Err(format!(
            "{}:{line}: expected a bracketed string list like [\"a\", \"b\"]; got `{text}`",
            path.display()
        )
        .into());
    };
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    inner
        .split(',')
        .map(|item| parse_string(path, line, item.trim()))
        .collect()
}

/// Parses one double-quoted string; internal quotes and escapes are rejected
/// so the manifest grammar stays unambiguous.
fn parse_string(
    path: &Path,
    line: usize,
    text: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let Some(inner) = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
    else {
        return Err(format!(
            "{}:{line}: expected a double-quoted string; got `{text}`",
            path.display()
        )
        .into());
    };
    if inner.contains('"') || inner.contains('\\') {
        return Err(format!(
            "{}:{line}: string literals cannot contain quotes or escapes; got `{text}`",
            path.display()
        )
        .into());
    }
    Ok(inner.to_string())
}

/// A Rust module identifier: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// A dotted Python module name such as `os.path` or `_bisect`.
fn is_module_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('.')
        && !text.ends_with('.')
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '.'))
}

/// A CPython `Lib/test` module name such as `test_bisect`.
fn is_test_name(text: &str) -> bool {
    text.strip_prefix("test_").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
    })
}
