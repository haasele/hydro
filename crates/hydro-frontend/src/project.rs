//! `tea init --use-hydro-semantics` scaffolding API (`docs/HYDRO_SEMANTICS.md`).
//!
//! Tea owns the CLI; this module is the library entry point it calls, the way
//! `flutter create` is backed by a scaffolding function. The example lives in
//! one place ([`scaffold_files`]) so HS2 can replace the ordinary composable
//! call with `run` without touching the writer.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::config_codes;
use crate::diag::Diagnostic;
use crate::layers;

/// The example composable that every fresh Hydro project starts with.
pub const GREETING_SOURCE: &str = "\
\"\"\"Public composables for this application.\"\"\"


def greeting(name: str) -> str:
    \"\"\"Return a friendly greeting.\"\"\"
    return \"Hello, \" + name + \"!\"
";

/// The application entry point.
///
/// HS1 has no auto-import registry yet, so this uses an ordinary import and
/// call. HS2 introduces `run` and will update this constant in one place.
pub const MAIN_SOURCE: &str = "\
\"\"\"Application entry point.\"\"\"

from composables.greeting import greeting

print(greeting(\"Hydro\"))
";

/// Model directories created by init, one per checked kind.
pub const MODEL_KINDS: [&str; 6] = [
    "classes",
    "dataclasses",
    "enums",
    "protocols",
    "typeddicts",
    "exceptions",
];

/// One file written by [`init_project`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScaffoldFile {
    /// `/`-separated path relative to the project root.
    pub relative: String,
    pub contents: String,
}

/// Returns the complete example layout for `project_name`.
///
/// The result is deterministic; the writer preserves the order so an editor or
/// test can compare it with the created tree.
pub fn scaffold_files(project_name: &str) -> Vec<ScaffoldFile> {
    let mut files = vec![
        ScaffoldFile {
            relative: "composables/greeting.py".to_string(),
            contents: GREETING_SOURCE.to_string(),
        },
        ScaffoldFile {
            relative: "executors/main.py".to_string(),
            contents: MAIN_SOURCE.to_string(),
        },
        ScaffoldFile {
            relative: "connectors/.gitkeep".to_string(),
            contents: String::new(),
        },
        ScaffoldFile {
            relative: "api/.gitkeep".to_string(),
            contents: String::new(),
        },
    ];
    for kind in MODEL_KINDS {
        files.push(ScaffoldFile {
            relative: format!("models/{kind}/.gitkeep"),
            contents: String::new(),
        });
    }
    files.push(ScaffoldFile {
        relative: "hydro.toml".to_string(),
        contents: toml_source(project_name),
    });
    files
}

/// The `hydro.toml` written by init: Hydro semantics on, strict types, and the
/// predefined application entry point used by `tea build`/`tea brew`.
pub fn toml_source(project_name: &str) -> String {
    let escaped = project_name.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "\
[project]
name = \"{escaped}\"
semantics = \"hydro\"

[types]
mode = \"strict\"

[app]
entry = \"executors.main\"
"
    )
}

/// Writes the layout into a new or empty `root` and refuses to overwrite
/// existing files.
///
/// The example is checked by the layer checker before the call returns, so a
/// regression in the template fails init instead of creating a broken project.
pub fn init_project(root: &Path, project_name: &str) -> Result<Vec<PathBuf>, Vec<Diagnostic>> {
    if project_name.trim().is_empty() {
        return Err(vec![init_error(
            root,
            "project name must not be empty",
            "pass a non-empty `name` to the init function",
        )]);
    }
    if root.exists() && !root.is_dir() {
        return Err(vec![init_error(
            root,
            "project path exists and is not a directory",
            "choose a new directory or remove the file",
        )]);
    }

    let files = scaffold_files(project_name);
    check_targets(root, &files)?;

    fs::create_dir_all(root).map_err(|error| {
        vec![init_error(
            root,
            format!("cannot create project directory: {error}"),
            "check the parent directory permissions",
        )]
    })?;

    let mut written = Vec::with_capacity(files.len());
    for file in &files {
        let path = root.join(&file.relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                vec![init_error(
                    &path,
                    format!("cannot create directory: {error}"),
                    "check the directory permissions",
                )]
            })?;
        }
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| {
                vec![init_error(
                    &path,
                    format!("refusing to overwrite existing file: {error}"),
                    "choose an empty directory",
                )]
            })?;
        handle
            .write_all(file.contents.as_bytes())
            .map_err(|error| {
                vec![init_error(
                    &path,
                    format!("cannot write file: {error}"),
                    "check the file permissions",
                )]
            })?;
        written.push(path);
    }

    let checked = layers::check_project(root);
    if !checked.diagnostics.is_empty() {
        return Err(checked.diagnostics);
    }
    Ok(written)
}

fn check_targets(root: &Path, files: &[ScaffoldFile]) -> Result<(), Vec<Diagnostic>> {
    for file in files {
        let path = root.join(&file.relative);
        if path.exists() {
            return Err(vec![init_error(
                &path,
                format!("refusing to overwrite existing file `{}`", path.display()),
                "choose an empty directory",
            )]);
        }
    }
    Ok(())
}

fn init_error(path: &Path, message: impl Into<String>, help: impl Into<String>) -> Diagnostic {
    Diagnostic::new(&path.to_string_lossy(), 1, 1, message)
        .with_code(config_codes::CONFIG)
        .with_help(help)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "hydro-init-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ))
    }

    #[test]
    fn init_writes_the_layout_and_passes_the_checker() {
        let root = temp_path("layout");
        let written = init_project(&root, "demo").expect("init");
        assert!(written
            .iter()
            .any(|path| path.ends_with("composables/greeting.py")));
        assert!(written
            .iter()
            .any(|path| path.ends_with("executors/main.py")));
        assert!(written.iter().any(|path| path.ends_with("hydro.toml")));
        for kind in MODEL_KINDS {
            assert!(root.join("models").join(kind).is_dir(), "missing {kind}");
        }
        let checked = layers::check_project(&root);
        assert!(
            checked.diagnostics.is_empty(),
            "the example must pass the checker: {:?}",
            checked.diagnostics
        );
        let toml = fs::read_to_string(root.join("hydro.toml")).expect("hydro.toml");
        assert!(toml.contains("semantics = \"hydro\""));
        assert!(toml.contains("entry = \"executors.main\""));
        let program = crate::check_file_resolved(&root.join("executors/main.py"))
            .expect("the example must also compile");
        assert!(!program.functions.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn init_preserves_unrelated_files_in_an_existing_directory() {
        let root = temp_path("unrelated");
        fs::create_dir_all(&root).expect("create root");
        fs::write(root.join("README.md"), "keep me").expect("write file");
        init_project(&root, "demo").expect("init into a directory with unrelated files");
        assert_eq!(
            fs::read_to_string(root.join("README.md")).expect("file kept"),
            "keep me"
        );
        assert!(root.join("composables/greeting.py").is_file());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn init_refuses_to_overwrite_an_existing_scaffold_file() {
        let root = temp_path("existing-file");
        fs::create_dir_all(root.join("composables")).expect("create composables");
        fs::write(root.join("composables/greeting.py"), "old").expect("write");
        let diagnostics = init_project(&root, "demo").expect_err("existing file");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("refusing to overwrite")),
            "{diagnostics:?}"
        );
        assert_eq!(
            fs::read_to_string(root.join("composables/greeting.py")).expect("kept"),
            "old"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn empty_project_name_is_rejected() {
        let root = temp_path("empty-name");
        let diagnostics = init_project(&root, "  ").expect_err("empty name");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("must not be empty")),
            "{diagnostics:?}"
        );
        let _ = fs::remove_dir_all(root);
    }
}
