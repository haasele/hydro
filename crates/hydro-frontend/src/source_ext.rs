//! Source file extensions.
//!
//! Hydro Semantics projects write their sources as `.hy`; the extension is
//! reserved for that mode. Everything else (and every Python file inside a
//! Hydro Semantics project, which stays valid) is `.py`. A `.hy` file compiled
//! outside Hydro Semantics is rejected (`HYD0408`), so the extension never
//! leaks into default Python-compatible compilation.

use std::path::Path;

/// The extension of Hydro Semantics sources.
pub const HYDRO_EXTENSION: &str = "hy";

/// Whether `path` names a Hydro or Python source file.
pub fn is_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension == "py" || extension == HYDRO_EXTENSION)
}

/// Whether `path` is a `.hy` file.
pub fn is_hydro_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension == HYDRO_EXTENSION)
}

/// `name` without a trailing `.hy` or `.py`, or `None` when it has neither.
pub fn strip_source_suffix(name: &str) -> Option<&str> {
    name.strip_suffix(".hy")
        .or_else(|| name.strip_suffix(".py"))
}

/// Whether the file name is a package initializer (`__init__.hy`/`__init__.py`).
pub fn is_init_name(name: &str) -> bool {
    matches!(name, "__init__.hy" | "__init__.py")
}

/// Whether `root` is a Hydro Semantics project root, where `.hy` modules are
/// importable: it holds a `hydro.toml` or a `composables/` directory.
pub fn is_hydro_root(root: &Path) -> bool {
    root.join("hydro.toml").is_file() || root.join("composables").is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_both_extensions() {
        assert!(is_source_path(Path::new("a/b.hy")));
        assert!(is_source_path(Path::new("a/b.py")));
        assert!(!is_source_path(Path::new("a/b.txt")));
        assert!(is_hydro_path(Path::new("b.hy")));
        assert!(!is_hydro_path(Path::new("b.py")));
    }

    #[test]
    fn strips_either_suffix() {
        assert_eq!(strip_source_suffix("auth.hy"), Some("auth"));
        assert_eq!(strip_source_suffix("auth.py"), Some("auth"));
        assert_eq!(strip_source_suffix("auth"), None);
        assert!(is_init_name("__init__.hy"));
        assert!(!is_init_name("init.hy"));
    }
}
