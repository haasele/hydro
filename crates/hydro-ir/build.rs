//! Generates the stdlib module registry from `src/stdlib/specs/*.rs`.
//!
//! Every spec file declares one or more `pub static IDENT: ModuleSpec`. The
//! build script scans those declarations (a simple whole-line pattern) and
//! writes `$OUT_DIR/modules_generated.rs` with:
//!
//! * a `mod specs { ... }` block of `#[path]` declarations for the files,
//! * one `pub use specs::<file>::<IDENT>;` per spec so `stdlib::IDENT` keeps
//!   working,
//! * `pub static MODULES: &[&ModuleSpec]` in the historical order.
//!
//! `ORDER` pins the order that existed before the split (the order is
//! observable and snapshot-tested). Statics from files not listed there are
//! appended sorted by file name, so adding a new spec file needs no edit to
//! any shared source file.
//!
//! A file under `src/stdlib/specs/` must contain at least one module spec;
//! `tests.rs` is the only reserved name (it holds cross-module tests and is
//! declared separately).

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Historical `MODULES` order, preserved byte-for-byte by the snapshot test.
const ORDER: &[&str] = &[
    "MATH",
    "IO",
    "_IO",
    "FUNCTOOLS",
    "_FUNCTOOLS",
    "OPERATOR",
    "_OPERATOR",
    "BISECT",
    "_BISECT",
    "HEAPQ",
    "_HEAPQ",
    "COLORSYS",
    "KEYWORD",
    "STAT",
    "_STAT",
    "TIME",
    "SYS",
    "BUILTINS",
    "RANDOM",
    "PLATFORM",
    "PATHLIB",
    "STATISTICS",
    "JSON",
    "CSV",
    "OS",
    "OS_PATH",
    "PWD",
    "GRP",
    "RESOURCE",
    "FCNTL",
    "SYSLOG",
    "_SIGNAL",
    "TERMIOS",
    "ARRAY",
    "CMATH",
    "RE_CONSTANTS_MODULE",
    "RE_COMPILER",
    "RE_PARSER",
    "THREAD",
    "THREADING",
    "QUEUE",
    "HTML",
    "HTML_PARSER",
    "HTML_ENTITIES",
    "RICH_STATUS",
    "MULTIPROCESSING",
    "PICKLE",
    "ARGPARSE",
    "COLLECTIONS",
    "_COLLECTIONS",
    "_CODECS",
    "_IMP",
    "_OPCODE",
    "_STRING",
    "_WEAKREF",
    "RE",
    "SOCKET",
    "_SOCKET",
    "SELECT",
    "SELECTORS",
    "SSL",
    "_SSL",
    "ASYNCIO",
    "ASYNCIO_COROUTINES",
    "ASYNCIO_EVENTS",
    "ASYNCIO_STAGGERED",
    "ERRNO",
    "UNITTEST",
    "UNITTEST_UTIL",
    "UNITTEST_RESULT",
    "PYTEST",
    "BINASCII",
    "BASE64",
    "QUOPRI",
    "FNMATCH",
    "GETOPT",
    "MIMETYPES",
    "TMPFILE",
    "SHUTIL",
    "TEXTWRAP",
    "TIMEIT",
    "DATACLASSES",
    "DATETIME",
    "CONTEXTLIB",
    "TYPING",
    "ABC",
    "ANNOTATIONLIB",
    "FUTURE",
    "TYPES",
    "INSPECT",
    "ITERTOOLS",
    "AST",
    "FRACTIONS",
    "IMPORTLIB",
    "IMPORTLIB_UTIL",
    "IMPORTLIB_MACHINERY",
    "IMPORTLIB_METADATA",
    "IMPORTLIB_RESOURCES",
    "IMPORTLIB_ABC",
    "WARNINGS",
    "_WARNINGS",
    "MARSHAL",
    "_TOKENIZE",
    "TOKEN",
    "CODECS",
    "_COLLECTIONS_ABC",
    "COLLECTIONS_ABC",
    "GC",
    "ATEXIT",
    "SITE",
    "_CONTEXTVARS",
    "CONTEXTVARS",
    "CTYPES",
    "_CTYPES",
    "LOCALE",
    "SYSCONFIG",
    "ZONEINFO",
    "DECIMAL",
    "_DECIMAL",
    "_STRUCT",
    "STRUCT",
    "UNICODEDATA",
    "ZLIB",
    "GZIP",
    "MMAP",
    "HTTP",
    "HTTP_CLIENT",
    "HTTP_SERVER",
    "POSTGRES",
    "MEMCACHED",
    "_ABC",
    "_DATETIME",
    "_LOCALE",
    "_TYPES",
    "_TYPING",
    "_SRE",
    "POSIX",
    "POSIXPATH",
    "NTPATH",
    "_FROZEN_IMPORTLIB",
    "_FROZEN_IMPORTLIB_EXTERNAL",
    "IMPORTLIB_BOOTSTRAP_EXTERNAL",
    "ZIPIMPORT",
    "_SYSCONFIG",
    "FAULTHANDLER",
    "_SUGGESTIONS",
    "RUNPY",
    "_JSON",
    "_CSV",
    "_PICKLE",
    "_RANDOM",
    "_STATISTICS",
    "_QUEUE",
    "_ASYNCIO",
    "_MULTIPROCESSING",
    "_ZONEINFO",
    "_AST",
    "_TESTINTERNALCAPI",
    "_TESTBUFFER",
    "HASHLIB",
    "_HASHLIB",
    "_SHA1",
    "_SHA2",
    "_SHA3",
    "_MD5",
    "_BLAKE2",
    "_HMAC",
    "_UUID",
    "_BZ2",
    "_LZMA",
    "PYEXPAT",
    "SQLITE3",
    "_SQLITE3",
    "GDBM",
    "DBM",
    "READLINE",
    "CURSES",
    "_CODECS_CN",
    "_CODECS_JP",
    "_CODECS_KR",
    "_CODECS_TW",
    "_CODECS_HK",
    "_CODECS_ISO2022",
    "MULTIBYTECODEC",
    "_ZSTD",
    "HYDRO_SIDECAR",
];

const RUST_KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
    "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where",
    "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "try",
];

struct SpecFile {
    path: PathBuf,
    file_name: String,
    module_ident: String,
    statics: Vec<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR")
        .map_err(|error| format!("CARGO_MANIFEST_DIR is set by cargo: {error}"))?;
    let specs_dir = PathBuf::from(manifest_dir).join("src/stdlib/specs");
    println!("cargo:rerun-if-changed=src/stdlib/specs");

    let files = scan_spec_files(&specs_dir)?;

    let mut module_of: BTreeMap<&str, &str> = BTreeMap::new();
    let mut file_of: BTreeMap<&str, &str> = BTreeMap::new();
    for file in &files {
        for name in &file.statics {
            module_of.insert(name, &file.module_ident);
            file_of.insert(name, &file.file_name);
        }
    }

    let mut ordered: Vec<&str> = Vec::with_capacity(module_of.len());
    let mut in_order: BTreeSet<&str> = BTreeSet::new();
    for &name in ORDER {
        if !in_order.insert(name) {
            return Err(
                format!("crates/hydro-ir/build.rs: ORDER lists `{name}` more than once",).into(),
            );
        }
        if !module_of.contains_key(name) {
            return Err(format!(
                "crates/hydro-ir/build.rs: ORDER lists `{name}`, but no file under \
                 src/stdlib/specs/ declares `pub static {name}: ModuleSpec`",
            )
            .into());
        }
        ordered.push(name);
    }
    let mut extras: Vec<&str> = module_of
        .keys()
        .copied()
        .filter(|name| !in_order.contains(name))
        .collect();
    extras.sort_by_key(|name| (file_of[name], *name));
    ordered.extend(extras);

    let mut generated = String::new();
    writeln!(
        generated,
        "// @generated by crates/hydro-ir/build.rs from src/stdlib/specs/*.rs."
    )?;
    writeln!(generated, "mod specs {{")?;
    for file in &files {
        writeln!(generated, "    #[path = {}]", path_literal(&file.path))?;
        if needs_snake_case_allow(&file.module_ident) {
            writeln!(generated, "    #[allow(non_snake_case)]")?;
        }
        writeln!(generated, "    pub mod {};", file.module_ident)?;
    }
    let tests_path = specs_dir.join("tests.rs");
    if tests_path.is_file() {
        writeln!(generated, "    #[cfg(test)]")?;
        writeln!(generated, "    #[path = {}]", path_literal(&tests_path))?;
        writeln!(generated, "    mod tests;")?;
    }
    writeln!(generated, "}}")?;
    writeln!(generated)?;
    for name in &ordered {
        writeln!(generated, "pub use specs::{}::{name};", module_of[name])?;
    }
    writeln!(generated)?;
    writeln!(generated, "pub static MODULES: &[&ModuleSpec] = &[")?;
    for name in &ordered {
        writeln!(generated, "    &specs::{}::{name},", module_of[name])?;
    }
    writeln!(generated, "];")?;

    let out_dir =
        env::var("OUT_DIR").map_err(|error| format!("OUT_DIR is set by cargo: {error}"))?;
    let out_path = PathBuf::from(out_dir).join("modules_generated.rs");
    fs::write(&out_path, generated)
        .map_err(|error| format!("write {}: {error}", out_path.display()))?;
    Ok(())
}

fn scan_spec_files(dir: &Path) -> Result<Vec<SpecFile>, Box<dyn std::error::Error>> {
    let entries = fs::read_dir(dir)
        .map_err(|error| format!("read spec directory {}: {error}", dir.display()))?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("read spec directory entry: {error}"))?
            .path();
        if path.is_file() && path.extension().is_some_and(|extension| extension == "rs") {
            paths.push(path);
        }
    }
    paths.sort_by(|left, right| left.file_name().cmp(&right.file_name()));

    let mut files = Vec::new();
    for path in paths {
        let file_name = path
            .file_name()
            .ok_or_else(|| format!("spec path {} has no file name", path.display()))?
            .to_string_lossy()
            .into_owned();
        let stem = path
            .file_stem()
            .ok_or_else(|| format!("spec path {} has no file stem", path.display()))?
            .to_string_lossy()
            .into_owned();
        if stem == "tests" {
            continue;
        }
        if !is_identifier(&stem) {
            return Err(format!(
                "spec file {file_name}: file stem `{stem}` is not a valid Rust identifier",
            )
            .into());
        }
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("read spec file {}: {error}", path.display()))?;
        let mut statics = Vec::new();
        for (index, line) in source.lines().enumerate() {
            let line = line.trim_start();
            let Some(rest) = line.strip_prefix("pub static ") else {
                continue;
            };
            let Some((ident, tail)) = rest.split_once(": ModuleSpec") else {
                continue;
            };
            let ident = ident.trim();
            if !is_identifier(ident) {
                return Err(format!(
                    "{}:{}: `{ident}` is not a valid static identifier",
                    path.display(),
                    index + 1,
                )
                .into());
            }
            if !tail.trim_start().starts_with('=') {
                return Err(format!(
                    "{}:{}: expected `pub static {ident}: ModuleSpec = ...`",
                    path.display(),
                    index + 1,
                )
                .into());
            }
            statics.push(ident.to_string());
        }
        if statics.is_empty() {
            return Err(format!(
                "{}: no `pub static IDENT: ModuleSpec` declaration; every file under \
                 src/stdlib/specs/ must declare at least one module spec \
                 (tests.rs is the only reserved name)",
                path.display(),
            )
            .into());
        }
        files.push(SpecFile {
            path,
            file_name,
            module_ident: module_ident(&stem)?,
            statics,
        });
    }
    if files.is_empty() {
        return Err(format!("no spec files found in {}", dir.display()).into());
    }

    let mut owner: BTreeMap<&str, &str> = BTreeMap::new();
    for file in &files {
        for name in &file.statics {
            if let Some(previous) = owner.insert(name, &file.file_name) {
                return Err(format!(
                    "duplicate `pub static {name}: ModuleSpec` in {previous} and {}",
                    file.file_name,
                )
                .into());
            }
        }
    }
    Ok(files)
}

fn module_ident(stem: &str) -> Result<String, Box<dyn std::error::Error>> {
    if RUST_KEYWORDS.contains(&stem) {
        if matches!(stem, "self" | "Self" | "super" | "crate") {
            return Err(format!(
                "spec file {stem}.rs: `r#{stem}` is not a legal module identifier"
            )
            .into());
        }
        Ok(format!("r#{stem}"))
    } else {
        Ok(stem.to_string())
    }
}

/// `non_snake_case` rejects repeated underscores in the interior of a module
/// name (`re__compiler` from `re._compiler`), but allows boundary runs such
/// as `__future__`.
fn needs_snake_case_allow(module_ident: &str) -> bool {
    module_ident.trim_matches('_').contains("__")
}

fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn path_literal(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for character in text.chars() {
        match character {
            '\\' => literal.push_str("\\\\"),
            '"' => literal.push_str("\\\""),
            _ => literal.push(character),
        }
    }
    literal.push('"');
    literal
}
