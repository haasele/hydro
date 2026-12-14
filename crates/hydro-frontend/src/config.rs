//! `hydro.toml` discovery and strict parsing (`docs/HYDRO_SEMANTICS.md`).
//!
//! Only the small, documented grammar is accepted: sections `[project]`,
//! `[types]`, `[app]`, `[conventions]` and `[build]`, string values (and the
//! boolean `[build] prune`), comments and blank lines. Unknown sections, keys
//! or values are errors instead of being ignored, so a typo cannot silently
//! select the wrong semantics mode or typing mode.
//!
//! Activation contract for the toolchain:
//!
//! * `--use-hydro-semantics` sets [`CompileOptions::semantics`] to
//!   [`SemanticsMode::HydroNative`] directly.
//! * Without the flag, [`options_for_path`] discovers the nearest `hydro.toml`
//!   and activates the mode only when the file contains `semantics = "hydro"`.
//!   The mere presence of the file, or of a `composables/` directory, changes
//!   nothing.
//! * There is deliberately no environment variable.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use hydro_ir::SemanticsMode;

use crate::conventions::{convention_codes, ConventionConfig};
use crate::diag::Diagnostic;
use crate::strict::{CompileOptions, TypeMode};

/// File name of the project configuration.
pub const CONFIG_FILE: &str = "hydro.toml";

/// Configuration diagnostics. They share the `HYD04xx` block with the layer
/// checker so tooling can tell project-semantics errors apart from ordinary
/// Python diagnostics.
pub mod config_codes {
    /// A malformed `hydro.toml`, an unknown key/section or an invalid value.
    pub const CONFIG: &str = "HYD0401";
}

/// Parsed values of a `hydro.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectConfig {
    /// `[project] name`.
    pub name: Option<String>,
    /// `[project] entry` (the project entry module).
    pub entry: Option<String>,
    /// `[project] semantics` or a top-level `semantics`.
    pub semantics: Option<SemanticsMode>,
    /// `[types] mode`.
    pub types: Option<TypeMode>,
    /// `[app] entry` (the predefined application entry point).
    pub app_entry: Option<String>,
    /// `[conventions]` naming keys and per-rule severities.
    pub conventions: Option<ConventionConfig>,
    /// `[build] prune` (default `true`): hydro native dead-code pruning.
    pub prune: Option<bool>,
}

/// A configuration file found by walking up from an entry path.
#[derive(Clone, Debug)]
pub struct DiscoveredConfig {
    /// Project root: the directory containing `hydro.toml`.
    pub root: PathBuf,
    /// Absolute or caller-relative path of the configuration file.
    pub path: PathBuf,
    /// Parsed configuration.
    pub config: ProjectConfig,
}

/// Finds the nearest ancestor directory of `start` that contains
/// `hydro.toml`.
///
/// `start` may be a file or a directory. The function does not read the file.
pub fn find_project_root(start: &Path) -> Option<PathBuf> {
    let mut current =
        if start.is_file() || start.extension().is_some_and(|extension| extension == "py") {
            start.parent()
        } else {
            Some(start)
        };
    while let Some(directory) = current {
        if directory.join(CONFIG_FILE).is_file() {
            return Some(directory.to_path_buf());
        }
        current = directory.parent();
    }
    None
}

/// Loads the nearest `hydro.toml` for `entry`, or returns `None` when no file
/// exists. Parse errors are returned as diagnostics; a project without a
/// configuration file is not an error.
pub fn discover(entry: &Path) -> Result<Option<DiscoveredConfig>, Vec<Diagnostic>> {
    let Some(root) = find_project_root(entry) else {
        return Ok(None);
    };
    let path = root.join(CONFIG_FILE);
    let source = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) => {
            return Err(vec![Diagnostic::new(
                &path.to_string_lossy(),
                1,
                1,
                format!("cannot read '{}': {error}", path.display()),
            )
            .with_code(config_codes::CONFIG)
            .with_help("check the project configuration file and its permissions")]);
        }
    };
    let config = parse_hydro_toml(&source, &path.to_string_lossy())?;
    Ok(Some(DiscoveredConfig { root, path, config }))
}

/// Builds compile options from the nearest `hydro.toml`.
///
/// The flag-based activation stays the caller's job: pass
/// [`CompileOptions::with_semantics`]. This helper only implements the
/// `hydro.toml` half of the contract.
pub fn options_for_path(entry: &Path) -> Result<CompileOptions, Vec<Diagnostic>> {
    let mut options = CompileOptions::default();
    if let Some(discovered) = discover(entry)? {
        if let Some(semantics) = discovered.config.semantics {
            options.semantics = semantics;
        }
        if let Some(types) = discovered.config.types {
            options.types = types;
        }
        if let Some(prune) = discovered.config.prune {
            options.prune = options.prune && prune;
        }
    }
    Ok(options)
}

/// Parses `hydro.toml` source with strict unknown-key/value handling.
pub fn parse_hydro_toml(source: &str, path: &str) -> Result<ProjectConfig, Vec<Diagnostic>> {
    let mut config = ProjectConfig::default();
    let mut section = Section::Root;
    let mut seen: HashSet<(Section, String)> = HashSet::new();
    let mut diagnostics = Vec::new();

    for (index, raw_line) in source.lines().enumerate() {
        let line_number = index as u32 + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                diagnostics.push(config_error(
                    path,
                    line_number,
                    "malformed section header: expected `[name]`",
                    "write `[project]`, `[types]` or `[app]`",
                ));
                continue;
            }
            let name = line[1..line.len() - 1].trim();
            section = match name {
                "project" => Section::Project,
                "types" => Section::Types,
                "app" => Section::App,
                "conventions" => Section::Conventions,
                "build" => Section::Build,
                _ => {
                    diagnostics.push(config_error(
                        path,
                        line_number,
                        format!("unknown section `[{name}]`"),
                        "known sections are `[project]`, `[types]`, `[app]`, `[conventions]` and `[build]`",
                    ));
                    Section::Unknown
                }
            };
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            diagnostics.push(config_error(
                path,
                line_number,
                "expected `key = \"value\"`",
                "each configuration line assigns a quoted string value (or `true`/`false` for `[build] prune`)",
            ));
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() {
            diagnostics.push(config_error(
                path,
                line_number,
                "missing key before `=`",
                "write a documented key such as `semantics`",
            ));
            continue;
        }
        if section == Section::Build && key == "prune" {
            let Some(prune) = parse_bool(value) else {
                diagnostics.push(config_error(
                    path,
                    line_number,
                    "value for `prune` must be `true` or `false`",
                    "write `prune = false` to disable dead-code pruning",
                ));
                continue;
            };
            if !seen.insert((section, key.to_string())) {
                diagnostics.push(config_error(
                    path,
                    line_number,
                    format!("duplicate key `{key}`"),
                    "remove the repeated assignment",
                ));
                continue;
            }
            config.prune = Some(prune);
            continue;
        }
        let Some(value) = parse_string(value) else {
            diagnostics.push(config_error(
                path,
                line_number,
                format!("value for `{key}` must be a quoted string"),
                "write the value in double quotes, for example `semantics = \"hydro\"`",
            ));
            continue;
        };

        if !seen.insert((section, key.to_string())) {
            diagnostics.push(config_error(
                path,
                line_number,
                format!("duplicate key `{key}`"),
                "remove the repeated assignment",
            ));
            continue;
        }

        match (section, key) {
            (Section::Root, "semantics") => match SemanticsMode::parse(&value) {
                Some(mode) => config.semantics = Some(mode),
                None => diagnostics.push(config_error(
                    path,
                    line_number,
                    format!("unknown semantics value `{value}`"),
                    "use `semantics = \"hydro\"` or `semantics = \"python\"`",
                )),
            },
            (Section::Project, "name") => {
                if value.is_empty() {
                    diagnostics.push(config_error(
                        path,
                        line_number,
                        "project name must not be empty",
                        "write a non-empty `[project] name`",
                    ));
                } else {
                    config.name = Some(value);
                }
            }
            (Section::Project, "entry") => config.entry = Some(value),
            (Section::Project, "semantics") => match SemanticsMode::parse(&value) {
                Some(mode) => config.semantics = Some(mode),
                None => diagnostics.push(config_error(
                    path,
                    line_number,
                    format!("unknown semantics value `{value}`"),
                    "use `semantics = \"hydro\"` or `semantics = \"python\"`",
                )),
            },
            (Section::Types, "mode") => match TypeMode::parse(&value) {
                Some(mode) => config.types = Some(mode),
                None => diagnostics.push(config_error(
                    path,
                    line_number,
                    format!("unknown types mode `{value}`"),
                    "use `mode = \"strict\"`, `mode = \"implied\"` or `mode = \"none\"`",
                )),
            },
            (Section::App, "entry") => config.app_entry = Some(value),
            (Section::Build, "prune") => unreachable!("handled before string parsing"),
            (Section::Conventions, _) => {
                let conventions = config
                    .conventions
                    .get_or_insert_with(ConventionConfig::default);
                if let Err((message, help)) = conventions.insert(key, &value) {
                    diagnostics.push(
                        Diagnostic::new(path, line_number, 1, message)
                            .with_code(convention_codes::CONFIG)
                            .with_help(help),
                    );
                }
            }
            (Section::Unknown, _) => {}
            (_, _) => {
                let known = match section {
                    Section::Root => "`semantics`",
                    Section::Project => "`name`, `entry`, `semantics`",
                    Section::Types => "`mode`",
                    Section::App => "`entry`",
                    Section::Build => "`prune`",
                    Section::Conventions => "",
                    Section::Unknown => "",
                };
                diagnostics.push(config_error(
                    path,
                    line_number,
                    format!("unknown key `{key}`"),
                    format!("known keys in this section are {known}"),
                ));
            }
        }
    }

    if diagnostics.is_empty() {
        Ok(config)
    } else {
        diagnostics.sort_by_key(|diagnostic| (diagnostic.line, diagnostic.col));
        diagnostics.dedup();
        Err(diagnostics)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    Root,
    Project,
    Types,
    App,
    Conventions,
    Build,
    Unknown,
}

fn config_error(
    path: &str,
    line: u32,
    message: impl Into<String>,
    help: impl Into<String>,
) -> Diagnostic {
    Diagnostic::new(path, line, 1, message)
        .with_code(config_codes::CONFIG)
        .with_help(help)
}

/// Removes a trailing `#` comment without touching quoted text.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some('"') if character == '\\' => escaped = true,
            Some(active) if character == active => quote = None,
            None if character == '"' || character == '\'' => quote = Some(character),
            None if character == '#' => return &line[..index],
            _ => {}
        }
    }
    line
}

/// Parses a bare TOML boolean (`true` or `false`).
fn parse_bool(text: &str) -> Option<bool> {
    match text {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Parses one quoted TOML string. Returns `None` for anything else, including
/// trailing garbage after the closing quote.
fn parse_string(text: &str) -> Option<String> {
    let mut characters = text.chars();
    let quote = characters.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut value = String::new();
    let mut escaped = false;
    while let Some(character) = characters.next() {
        if escaped {
            let decoded = match character {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '\\' => '\\',
                '"' => '"',
                '\'' => '\'',
                _ => return None,
            };
            value.push(decoded);
            escaped = false;
            continue;
        }
        if character == '\\' && quote == '"' {
            escaped = true;
            continue;
        }
        if character == quote {
            return characters.next().is_none().then_some(value);
        }
        value.push(character);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_configuration() {
        let source = "\
# project settings
[project]
name = \"demo\"          # the project name
semantics = \"hydro\"
entry = \"executors.main\"

[types]
mode = \"implied\"

[app]
entry = \"executors.main\"
";
        let config = parse_hydro_toml(source, "hydro.toml").expect("valid config");
        assert_eq!(config.name.as_deref(), Some("demo"));
        assert_eq!(config.entry.as_deref(), Some("executors.main"));
        assert_eq!(config.app_entry.as_deref(), Some("executors.main"));
        assert_eq!(config.semantics, Some(SemanticsMode::HydroNative));
        assert_eq!(config.types, Some(TypeMode::Implied));
    }

    #[test]
    fn top_level_semantics_is_accepted() {
        let config = parse_hydro_toml("semantics = 'hydro'\n", "hydro.toml").expect("config");
        assert_eq!(config.semantics, Some(SemanticsMode::HydroNative));
    }

    #[test]
    fn a_file_without_semantics_activates_nothing() {
        let config = parse_hydro_toml("[project]\nname = \"demo\"\n", "hydro.toml")
            .expect("config without semantics");
        assert_eq!(config.semantics, None);
    }

    #[test]
    fn unknown_keys_sections_and_values_are_errors() {
        let cases = [
            ("[project]\nunknown = \"x\"\n", "unknown key `unknown`"),
            ("[wat]\nname = \"x\"\n", "unknown section `[wat]`"),
            ("semantics = \"maybe\"\n", "unknown semantics value `maybe`"),
            ("[types]\nmode = \"hard\"\n", "unknown types mode `hard`"),
            ("semantics = hydro\n", "must be a quoted string"),
            ("just words\n", "expected `key = \"value\"`"),
            ("[project\n", "malformed section header"),
        ];
        for (source, expected) in cases {
            let diagnostics = parse_hydro_toml(source, "hydro.toml").expect_err(source);
            assert!(
                diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.message.contains(expected)),
                "{source:?}: expected {expected:?}, got {diagnostics:?}"
            );
            assert!(
                diagnostics
                    .iter()
                    .all(|diagnostic| diagnostic.code == config_codes::CONFIG),
                "{diagnostics:?}"
            );
        }
    }

    #[test]
    fn duplicate_keys_are_rejected() {
        let diagnostics = parse_hydro_toml("[project]\nname = \"a\"\nname = \"b\"\n", "hydro.toml")
            .expect_err("duplicate");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("duplicate key `name`")),
            "{diagnostics:?}"
        );
    }

    fn temp_project(name: &str, config: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "hydro-config-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(path.join("executors")).expect("create project");
        fs::write(path.join(CONFIG_FILE), config).expect("write config");
        path
    }

    #[test]
    fn discovers_the_project_root_by_walking_up() {
        let root = temp_project("discover", "[project]\nname = \"demo\"\n");
        let entry = root.join("executors").join("main.py");
        fs::write(&entry, "print('hi')\n").expect("write entry");
        assert_eq!(find_project_root(&entry), Some(root.clone()));
        let discovered = discover(&entry).expect("discover").expect("config");
        assert_eq!(discovered.root, root);
        let options = options_for_path(&entry).expect("options");
        assert_eq!(options.semantics, SemanticsMode::PythonCompatible);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hydro_key_activates_the_mode_through_options() {
        let root = temp_project(
            "activate",
            "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n[types]\nmode = \"none\"\n",
        );
        let entry = root.join("executors").join("main.py");
        fs::write(&entry, "print('hi')\n").expect("write entry");
        let options = options_for_path(&entry).expect("options");
        assert_eq!(options.semantics, SemanticsMode::HydroNative);
        assert_eq!(options.types, TypeMode::None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_prune_accepts_booleans_and_rejects_bad_values() {
        let config = parse_hydro_toml("[build]\nprune = false\n", "hydro.toml").expect("config");
        assert_eq!(config.prune, Some(false));
        let config = parse_hydro_toml("[build]\nprune = true\n", "hydro.toml").expect("config");
        assert_eq!(config.prune, Some(true));
        for source in [
            "[build]\nprune = yes\n",
            "[build]\nprune = \"false\"\n",
            "[build]\nother = true\n",
        ] {
            let diagnostics = parse_hydro_toml(source, "hydro.toml").expect_err(source);
            assert!(
                diagnostics
                    .iter()
                    .all(|diagnostic| diagnostic.code == config_codes::CONFIG),
                "{diagnostics:?}"
            );
        }
        let root = temp_project("build-prune", "[build]\nprune = false\n");
        let entry = root.join("executors").join("main.py");
        fs::write(&entry, "print('hi')\n").expect("write entry");
        let options = options_for_path(&entry).expect("options");
        assert!(!options.prune);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn string_values_keep_hashes_and_escapes() {
        assert_eq!(
            parse_string("\"a # b\""),
            Some("a # b".to_string()),
            "a # inside quotes is not a comment"
        );
        assert_eq!(parse_string("\"a\\nb\""), Some("a\nb".to_string()));
        assert_eq!(parse_string("\"a\" trailing"), None);
        assert_eq!(strip_comment("\"a # b\" # comment"), "\"a # b\" ");
    }
}
