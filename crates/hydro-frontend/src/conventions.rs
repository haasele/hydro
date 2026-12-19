//! Deterministic project conventions (`docs/HYDRO_SEMANTICS.md`, HS4).
//!
//! The compiler never learns a convention at build time. `suggest_conventions`
//! computes a proposal once from the existing project, with exact counts and
//! outliers (no confidence numbers). Only the `[conventions]` table in
//! `hydro.toml` is enforced by [`check_conventions`], so builds stay
//! reproducible and a proposal has no effect until it is written on explicit
//! confirmation.
//!
//! Rules are split into two exact groups:
//!
//! * naming, from the proposal or written by hand;
//! * closed-world graph rules: unused composables, duplicate/near-duplicate
//!   composable signatures, layer-skipping `run` calls and inconsistent return
//!   annotations inside one composable namespace.
//!
//! Heuristic style rules (function length, abstraction level, ...) do not exist
//! here by design. Every rule has its own `error | warn | note | off` severity;
//! a warning never fails a build unless the caller asks for `--deny`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rustpython_parser::ast::{self, Ranged, Visitor};
use rustpython_parser::text_size::{TextRange, TextSize};

use crate::composables::{Composable, ParamKind, Registry};
use crate::config::{self, CONFIG_FILE};
use crate::diag::{line_col, Diagnostic};
use crate::layers::{project_files, Role, MODEL_KINDS};
use crate::strict::{Suggestion, SuggestionKind};

/// Stable diagnostics for the conventions rules. The block is separate from the
/// HS1 layout codes so tooling can tell a convention from a hard structure
/// error.
pub mod convention_codes {
    /// A name does not follow the configured style for its kind.
    pub const NAMING: &str = "HYD0501";
    /// A composable is never referenced by the application.
    pub const UNUSED_COMPOSABLE: &str = "HYD0502";
    /// Two composables have the same or a near-identical signature.
    pub const DUPLICATE_SIGNATURE: &str = "HYD0503";
    /// A `run` call skips a layer of the dependency direction.
    pub const LAYER_SKIP: &str = "HYD0504";
    /// A namespace mixes annotated and unannotated public composables.
    pub const RETURN_ANNOTATION: &str = "HYD0505";
    /// An invalid `[conventions]` entry (unknown key, style or severity).
    pub const CONFIG: &str = "HYD0506";
}

/// The fixed order of project kinds. `models.<kind>` is one kind per checked
/// model directory.
pub const CONVENTION_KINDS: [&str; 10] = [
    "composables",
    "models.classes",
    "models.dataclasses",
    "models.enums",
    "models.protocols",
    "models.typeddicts",
    "models.exceptions",
    "executors",
    "connectors",
    "api",
];

/// The fixed order of name categories in a proposal and in a config key.
pub const CONVENTION_CATEGORIES: [&str; 6] = [
    "functions",
    "classes",
    "variables",
    "constants",
    "files",
    "directories",
];

/// A naming style that can be detected, proposed and enforced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NamingStyle {
    SnakeCase,
    PascalCase,
    UpperSnakeCase,
    CamelCase,
    KebabCase,
    /// A name that fits no supported style (for example `Max_Retries`).
    Other,
}

impl NamingStyle {
    /// Parses a configuration value. `other` is report-only and is deliberately
    /// not configurable.
    pub fn parse(value: &str) -> Option<NamingStyle> {
        Some(match value.trim() {
            "snake_case" => NamingStyle::SnakeCase,
            "pascal_case" => NamingStyle::PascalCase,
            "upper_snake_case" => NamingStyle::UpperSnakeCase,
            "camel_case" => NamingStyle::CamelCase,
            "kebab_case" => NamingStyle::KebabCase,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            NamingStyle::SnakeCase => "snake_case",
            NamingStyle::PascalCase => "pascal_case",
            NamingStyle::UpperSnakeCase => "upper_snake_case",
            NamingStyle::CamelCase => "camel_case",
            NamingStyle::KebabCase => "kebab_case",
            NamingStyle::Other => "other",
        }
    }

    /// Classifies one identifier or path component.
    pub fn classify(name: &str) -> NamingStyle {
        let name = name.trim();
        if name.is_empty() {
            return NamingStyle::Other;
        }
        if name.contains('-') {
            return NamingStyle::KebabCase;
        }
        let core = name.trim_matches('_');
        if core.is_empty() {
            return NamingStyle::SnakeCase;
        }
        let has_lower = core.chars().any(char::is_lowercase);
        let has_upper = core.chars().any(char::is_uppercase);
        if core.contains('_') {
            return if !has_lower && has_upper {
                NamingStyle::UpperSnakeCase
            } else if !has_upper {
                NamingStyle::SnakeCase
            } else {
                NamingStyle::Other
            };
        }
        if !has_lower && has_upper {
            NamingStyle::UpperSnakeCase
        } else if !has_upper {
            NamingStyle::SnakeCase
        } else if core.chars().next().is_some_and(char::is_uppercase) {
            NamingStyle::PascalCase
        } else {
            NamingStyle::CamelCase
        }
    }

    /// Rewrites `name` into `style`, preserving leading and trailing
    /// underscores (private and dunder names).
    pub fn normalize(name: &str, style: NamingStyle) -> String {
        let leading = name.len() - name.trim_start_matches('_').len();
        let trailing = name.len() - name.trim_end_matches('_').len();
        let core = name.trim_matches('_');
        let mut words = split_words(core);
        if words.is_empty() {
            words.push(core.to_string());
        }
        let joined = match style {
            NamingStyle::SnakeCase => words
                .iter()
                .map(|word| word.to_lowercase())
                .collect::<Vec<_>>()
                .join("_"),
            NamingStyle::UpperSnakeCase => words
                .iter()
                .map(|word| word.to_uppercase())
                .collect::<Vec<_>>()
                .join("_"),
            NamingStyle::KebabCase => words
                .iter()
                .map(|word| word.to_lowercase())
                .collect::<Vec<_>>()
                .join("-"),
            NamingStyle::PascalCase => words
                .iter()
                .map(|word| capitalize(word))
                .collect::<Vec<_>>()
                .join(""),
            NamingStyle::CamelCase => {
                let mut out = String::new();
                for (index, word) in words.iter().enumerate() {
                    if index == 0 {
                        out.push_str(&word.to_lowercase());
                    } else {
                        out.push_str(&capitalize(word));
                    }
                }
                out
            }
            NamingStyle::Other => core.to_string(),
        };
        format!("{}{}{}", "_".repeat(leading), joined, "_".repeat(trailing))
    }
}

fn capitalize(word: &str) -> String {
    let mut characters = word.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    let mut out = String::new();
    out.extend(first.to_uppercase());
    out.push_str(&characters.as_str().to_lowercase());
    out
}

/// Splits an identifier into words without a hidden dictionary.
fn split_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    for part in name.split(['_', '-']) {
        if part.is_empty() {
            continue;
        }
        let characters: Vec<char> = part.chars().collect();
        let mut start = 0;
        for index in 1..characters.len() {
            let previous = characters[index - 1];
            let current = characters[index];
            let next = characters.get(index + 1).copied();
            let lower_upper = previous.is_lowercase() && current.is_uppercase();
            let acronym = previous.is_uppercase()
                && current.is_uppercase()
                && next.is_some_and(char::is_lowercase);
            if lower_upper || acronym {
                words.push(characters[start..index].iter().collect());
                start = index;
            }
        }
        words.push(characters[start..].iter().collect());
    }
    words
}

/// A rule in the `[conventions]` table (`severity.<rule>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConventionRule {
    Naming,
    UnusedComposable,
    DuplicateSignature,
    LayerSkip,
    ReturnAnnotation,
}

impl ConventionRule {
    pub fn parse(value: &str) -> Option<ConventionRule> {
        Some(match value.trim() {
            "naming" => ConventionRule::Naming,
            "unused_composable" => ConventionRule::UnusedComposable,
            "duplicate_signature" => ConventionRule::DuplicateSignature,
            "layer_skip" => ConventionRule::LayerSkip,
            "return_annotation" => ConventionRule::ReturnAnnotation,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ConventionRule::Naming => "naming",
            ConventionRule::UnusedComposable => "unused_composable",
            ConventionRule::DuplicateSignature => "duplicate_signature",
            ConventionRule::LayerSkip => "layer_skip",
            ConventionRule::ReturnAnnotation => "return_annotation",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            ConventionRule::Naming => convention_codes::NAMING,
            ConventionRule::UnusedComposable => convention_codes::UNUSED_COMPOSABLE,
            ConventionRule::DuplicateSignature => convention_codes::DUPLICATE_SIGNATURE,
            ConventionRule::LayerSkip => convention_codes::LAYER_SKIP,
            ConventionRule::ReturnAnnotation => convention_codes::RETURN_ANNOTATION,
        }
    }

    /// Conservative defaults: exact graph violations are errors, style and
    /// dead-code findings are warnings.
    pub fn default_severity(self) -> Severity {
        match self {
            ConventionRule::LayerSkip => Severity::Error,
            ConventionRule::Naming
            | ConventionRule::UnusedComposable
            | ConventionRule::DuplicateSignature
            | ConventionRule::ReturnAnnotation => Severity::Warn,
        }
    }

    pub fn all() -> [ConventionRule; 5] {
        [
            ConventionRule::Naming,
            ConventionRule::UnusedComposable,
            ConventionRule::DuplicateSignature,
            ConventionRule::LayerSkip,
            ConventionRule::ReturnAnnotation,
        ]
    }
}

/// Per-rule severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Off,
    Note,
    Warn,
    Error,
}

impl Severity {
    pub fn parse(value: &str) -> Option<Severity> {
        Some(match value.trim() {
            "off" => Severity::Off,
            "note" => Severity::Note,
            "warn" => Severity::Warn,
            "error" => Severity::Error,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Off => "off",
            Severity::Note => "note",
            Severity::Warn => "warn",
            Severity::Error => "error",
        }
    }
}

/// The parsed `[conventions]` table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConventionConfig {
    /// `"<kind>.<category>" -> style`.
    pub naming: BTreeMap<String, NamingStyle>,
    /// Per-rule severity; absent rules use [`ConventionRule::default_severity`].
    pub severity: BTreeMap<ConventionRule, Severity>,
}

impl ConventionConfig {
    /// Adds one `key = "value"` entry. The caller turns the error into a
    /// located diagnostic.
    pub fn insert(&mut self, key: &str, value: &str) -> Result<(), (String, String)> {
        if let Some(rule) = ConventionRule::parse(key) {
            let Some(severity) = Severity::parse(value) else {
                return Err((
                    format!("unknown severity `{value}` for `{}`", rule.as_str()),
                    "use `off`, `note`, `warn` or `error`".to_string(),
                ));
            };
            self.severity.insert(rule, severity);
            return Ok(());
        }
        if let Some(rule) = key.strip_prefix("severity.") {
            let Some(rule) = ConventionRule::parse(rule) else {
                return Err((
                    format!("unknown convention rule `{rule}`"),
                    format!(
                        "known rules are {}",
                        ConventionRule::all()
                            .iter()
                            .map(|rule| format!("`{}`", rule.as_str()))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            };
            let Some(severity) = Severity::parse(value) else {
                return Err((
                    format!("unknown severity `{value}` for `{}`", rule.as_str()),
                    "use `off`, `note`, `warn` or `error`".to_string(),
                ));
            };
            self.severity.insert(rule, severity);
            return Ok(());
        }

        let Some((kind, category)) = key.rsplit_once('.') else {
            return Err((
                format!("invalid convention key `{key}`"),
                "write `<kind>.<category> = \"snake_case\"` or `severity.<rule> = \"warn\"`"
                    .to_string(),
            ));
        };
        if !valid_naming_key(kind, category) {
            return Err((
                format!("unknown convention kind/category `{key}`"),
                naming_key_help(),
            ));
        }
        let Some(style) = NamingStyle::parse(value) else {
            return Err((
                format!("unknown naming style `{value}` for `{key}`"),
                "use `snake_case`, `pascal_case`, `upper_snake_case`, `camel_case` or `kebab_case`"
                    .to_string(),
            ));
        };
        self.naming.insert(format!("{kind}.{category}"), style);
        Ok(())
    }

    pub fn naming_style(&self, kind: &str, category: &str) -> Option<NamingStyle> {
        self.naming.get(&format!("{kind}.{category}")).copied()
    }

    pub fn rule_severity(&self, rule: ConventionRule) -> Severity {
        self.severity
            .get(&rule)
            .copied()
            .unwrap_or_else(|| rule.default_severity())
    }

    pub fn is_empty(&self) -> bool {
        self.naming.is_empty() && self.severity.is_empty()
    }
}

fn valid_naming_key(kind: &str, category: &str) -> bool {
    if !CONVENTION_KINDS.contains(&kind) || !CONVENTION_CATEGORIES.contains(&category) {
        return false;
    }
    match category {
        "functions" => kind == "composables",
        "classes" => kind.starts_with("models."),
        "variables" | "constants" | "files" | "directories" => true,
        _ => false,
    }
}

fn naming_key_help() -> String {
    "use `<kind>.<category> = \"snake_case\"`; kinds are composables, models.classes, models.dataclasses, models.enums, models.protocols, models.typeddicts, models.exceptions, executors, connectors and api; categories are functions, classes, variables, constants, files and directories".to_string()
}

/// One detected style and its exact count.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StyleCount {
    pub style: NamingStyle,
    pub count: usize,
}

/// One name that does not follow the dominant style of its kind/category.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Outlier {
    pub name: String,
    pub style: NamingStyle,
    /// Project-relative file or directory path.
    pub file: String,
    pub line: u32,
}

/// The exact distribution of one category inside one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategoryProfile {
    pub category: &'static str,
    pub total: usize,
    pub counts: Vec<StyleCount>,
    /// The strict-majority style, or `None` on a tie, an empty category or a
    /// single sample. No confidence number is invented.
    pub dominant: Option<NamingStyle>,
    pub outliers: Vec<Outlier>,
}

/// The profile of one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindProfile {
    pub kind: String,
    pub categories: Vec<CategoryProfile>,
}

/// A one-shot convention proposal computed from the existing project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proposal {
    pub kinds: Vec<KindProfile>,
    /// The naming entries a confirmed proposal writes to `hydro.toml`.
    pub naming: BTreeMap<String, NamingStyle>,
}

impl Proposal {
    /// The proposed style for one kind/category, if the proposal is decisive.
    pub fn naming_style(&self, kind: &str, category: &str) -> Option<NamingStyle> {
        self.naming.get(&format!("{kind}.{category}")).copied()
    }

    /// Renders the canonical `[conventions]` table.
    pub fn to_toml(&self) -> String {
        let mut out = String::from("[conventions]\n");
        for (key, style) in &self.naming {
            out.push_str(&format!("{key} = \"{}\"\n", style.as_str()));
        }
        out
    }

    /// Human-readable proposal with exact counts and outliers.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if self.kinds.is_empty() {
            out.push_str("no project names found\n");
            return out;
        }
        for kind in &self.kinds {
            out.push_str(&format!("{}\n", kind.kind));
            for category in &kind.categories {
                let counts = category
                    .counts
                    .iter()
                    .map(|count| format!("{} {}", count.style.as_str(), count.count))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!(
                    "  {} ({} name{}): {}\n",
                    category.category,
                    category.total,
                    if category.total == 1 { "" } else { "s" },
                    counts
                ));
                if let Some(dominant) = category.dominant {
                    out.push_str(&format!("    dominant: {}\n", dominant.as_str()));
                }
                for outlier in &category.outliers {
                    out.push_str(&format!(
                        "    outlier: {} ({}) at {}:{}\n",
                        outlier.name,
                        outlier.style.as_str(),
                        outlier.file,
                        outlier.line
                    ));
                }
            }
        }
        if !self.naming.is_empty() {
            out.push_str("proposed [conventions]\n");
            for (key, style) in &self.naming {
                out.push_str(&format!("  {key} = \"{}\"\n", style.as_str()));
            }
        }
        out
    }
}

/// A single convention finding. `severity` is separate from the diagnostic so
/// the CLI can render `warning`/`note` without changing the stable code.
#[derive(Clone, Debug)]
pub struct Finding {
    pub rule: ConventionRule,
    pub severity: Severity,
    pub diagnostic: Diagnostic,
    pub suggestions: Vec<Suggestion>,
}

/// The result of a conventions check.
#[derive(Clone, Debug, Default)]
pub struct ConventionsReport {
    pub findings: Vec<Finding>,
}

impl ConventionsReport {
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }

    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.findings
            .iter()
            .map(|finding| finding.diagnostic.clone())
            .collect()
    }

    pub fn suggestions(&self) -> Vec<Suggestion> {
        self.findings
            .iter()
            .flat_map(|finding| finding.suggestions.iter().cloned())
            .collect()
    }

    /// Whether the report fails a build. `error` always fails; `warn` only with
    /// `deny_warnings` (`--deny`); `note` and `off` never fail.
    pub fn fails(&self, deny_warnings: bool) -> bool {
        self.findings.iter().any(|finding| {
            finding.severity == Severity::Error
                || (deny_warnings && finding.severity == Severity::Warn)
        })
    }
}

/// Computes the convention profile proposal from the existing project.
pub fn suggest_conventions(project: &Path) -> Proposal {
    let root = config::find_project_root(project).unwrap_or_else(|| project.to_path_buf());
    Project::scan(&root).proposal()
}

/// Checks the project against the `[conventions]` table in `hydro.toml`.
///
/// No table means no rule runs. A malformed project configuration is returned
/// as an error; malformed source files are skipped here because the compiler
/// owns their syntax diagnostics.
pub fn check_conventions(project: &Path) -> Result<ConventionsReport, Vec<Diagnostic>> {
    let Some(discovered) = config::discover(project)? else {
        return Ok(ConventionsReport::default());
    };
    let Some(config) = discovered.config.conventions else {
        return Ok(ConventionsReport::default());
    };
    Ok(check_conventions_with_config(&discovered.root, &config))
}

/// Checks the project against an already parsed convention configuration.
///
/// This is the deterministic seam used by tests and by a CLI that parses
/// `hydro.toml` itself. An empty configuration runs no rule.
pub fn check_conventions_with_config(
    project: &Path,
    config: &ConventionConfig,
) -> ConventionsReport {
    if config.is_empty() {
        return ConventionsReport::default();
    }
    let model = Project::scan(project);
    let registry = Registry::discover(project);
    let mut findings = Vec::new();
    check_naming(&model, config, &registry, &mut findings);
    check_unused_composables(&model, config, &registry, &mut findings);
    check_duplicate_signatures(config, &registry, &mut findings);
    check_layer_skips(&model, config, &registry, &mut findings);
    check_return_annotations(&model, config, &mut findings);
    findings.sort_by_key(|finding| {
        (
            finding.diagnostic.file.clone(),
            finding.diagnostic.line,
            finding.diagnostic.col,
            finding.rule,
            finding.diagnostic.message.clone(),
        )
    });
    findings.dedup_by(|a, b| {
        a.rule == b.rule
            && a.diagnostic.file == b.diagnostic.file
            && a.diagnostic.line == b.diagnostic.line
            && a.diagnostic.col == b.diagnostic.col
            && a.diagnostic.message == b.diagnostic.message
    });
    ConventionsReport { findings }
}

/// Writes a confirmed proposal into `hydro.toml`.
///
/// The existing `[conventions]` table is replaced; any explicit `severity.*`
/// lines are preserved so re-running the proposal does not silently reset the
/// user's severity policy. The result is parsed again before it is written.
pub fn write_conventions(project: &Path, proposal: &Proposal) -> Result<(), Vec<Diagnostic>> {
    let root = config::find_project_root(project).unwrap_or_else(|| project.to_path_buf());
    let path = root.join(CONFIG_FILE);
    let source = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) => {
            return Err(vec![Diagnostic::new(
                &path.to_string_lossy(),
                1,
                1,
                format!("cannot read `{}`: {error}", path.display()),
            )
            .with_code(config::config_codes::CONFIG)
            .with_help(
                "create the project configuration first, for example with `tea init`",
            )]);
        }
    };
    let (mut kept, severity) = strip_conventions_section(&source);
    if !kept.is_empty() && !kept.ends_with('\n') {
        kept.push('\n');
    }
    if !kept.is_empty() {
        kept.push('\n');
    }
    kept.push_str(&proposal.to_toml());
    for line in severity {
        kept.push_str(&line);
        kept.push('\n');
    }
    config::parse_hydro_toml(&kept, &path.to_string_lossy())?;
    if let Err(error) = fs::write(&path, kept) {
        return Err(vec![Diagnostic::new(
            &path.to_string_lossy(),
            1,
            1,
            format!("cannot write `{}`: {error}", path.display()),
        )
        .with_code(config::config_codes::CONFIG)]);
    }
    Ok(())
}

/// Applies every machine-applicable convention suggestion, grouped by file.
///
/// Returns the number of files written. Suggestions without a file or marked
/// non-applicable are ignored; re-running the check after this function is the
/// round-trip verification.
pub fn apply_convention_suggestions(
    project: &Path,
    suggestions: &[Suggestion],
) -> Result<usize, Vec<Diagnostic>> {
    let root = config::find_project_root(project).unwrap_or_else(|| project.to_path_buf());
    let mut by_file: BTreeMap<&str, Vec<&Suggestion>> = BTreeMap::new();
    let mut seen: BTreeSet<(&str, usize, usize, Option<&str>)> = BTreeSet::new();
    for suggestion in suggestions {
        if !suggestion.applicable {
            continue;
        }
        let Some(file) = suggestion.file.as_deref() else {
            continue;
        };
        if !seen.insert((
            file,
            suggestion.start,
            suggestion.end,
            suggestion.replacement.as_deref(),
        )) {
            continue;
        }
        by_file.entry(file).or_default().push(suggestion);
    }
    let mut written = 0;
    for (file, edits) in by_file {
        let path = root.join(file);
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) => {
                return Err(vec![Diagnostic::new(
                    &path.to_string_lossy(),
                    1,
                    1,
                    format!("cannot read `{}`: {error}", path.display()),
                )
                .with_code(crate::diag::codes::UNSUPPORTED)
                .with_help("the suggestion file no longer exists; rerun the check")]);
            }
        };
        let owned: Vec<Suggestion> = edits.into_iter().cloned().collect();
        let fixed = crate::strict::apply_suggestions(&source, &owned);
        if fixed != source {
            if let Err(error) = fs::write(&path, fixed) {
                return Err(vec![Diagnostic::new(
                    &path.to_string_lossy(),
                    1,
                    1,
                    format!("cannot write `{}`: {error}", path.display()),
                )
                .with_code(crate::diag::codes::UNSUPPORTED)]);
            }
            written += 1;
        }
    }
    Ok(written)
}

/// Removes `[conventions]` from a configuration, keeping the severity lines.
fn strip_conventions_section(source: &str) -> (String, Vec<String>) {
    let mut kept = String::new();
    let mut severity = Vec::new();
    let mut inside = false;
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            if trimmed
                .strip_prefix("[conventions]")
                .is_some_and(|rest| rest.trim_start().starts_with('#') || rest.trim().is_empty())
            {
                inside = true;
                continue;
            }
            inside = false;
            kept.push_str(line);
            kept.push('\n');
            continue;
        }
        if inside {
            if trimmed.starts_with("severity.") {
                severity.push(trimmed.to_string());
            }
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    severity.sort();
    (kept, severity)
}

// ---------------------------------------------------------------------------
// Project scan
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindingCategory {
    Variable,
    Constant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefKind {
    Name,
    Attribute,
}

struct FunctionInfo {
    name: String,
    span: TextRange,
    line: u32,
    col: u32,
    end_col: u32,
    return_annotation: Option<String>,
    args_end: usize,
    public: bool,
    returns_value: bool,
}

struct ClassInfo {
    name: String,
    span: TextRange,
    line: u32,
}

struct Binding {
    name: String,
    span: TextRange,
    category: BindingCategory,
    line: u32,
}

struct NameRef {
    id: String,
    span: TextRange,
    kind: RefKind,
}

struct AliasRef {
    id: String,
    span: TextRange,
}

struct AddressRef {
    address: String,
    components: Vec<(String, TextRange)>,
}

struct FileModel {
    rel: String,
    display: String,
    role: Role,
    kind: Option<String>,
    source: String,
    functions: Vec<FunctionInfo>,
    classes: Vec<ClassInfo>,
    bindings: Vec<Binding>,
    name_refs: Vec<NameRef>,
    alias_refs: Vec<AliasRef>,
    run_refs: Vec<AddressRef>,
    decorator_refs: Vec<AddressRef>,
    direct_calls: Vec<(Option<String>, String)>,
    entries: Vec<NameEntry>,
}

struct NameEntry {
    kind: String,
    category: &'static str,
    name: String,
    style: NamingStyle,
    /// Project-relative path used for display and profile output.
    file: String,
    /// Source file for an applicable rename, when the entry is a declaration.
    source_file: Option<String>,
    line: u32,
    span: Option<TextRange>,
    display: String,
}

struct Project {
    root: PathBuf,
    files: Vec<FileModel>,
}

impl Project {
    fn scan(root: &Path) -> Project {
        let mut files = Vec::new();
        for rel in project_files(root) {
            let Some(role) = rel.split('/').next().and_then(Role::from_component) else {
                continue;
            };
            let kind = kind_for_path(&rel);
            let display = root.join(&rel);
            let display_name = display.to_string_lossy().into_owned();
            let Ok(source) = fs::read_to_string(&display) else {
                continue;
            };
            let Some((module, expr_offsets, def_offsets)) = parse_file(&source, &display_name)
            else {
                continue;
            };
            let mut file = FileModel {
                rel,
                display: display_name,
                role,
                kind,
                source,
                functions: Vec::new(),
                classes: Vec::new(),
                bindings: Vec::new(),
                name_refs: Vec::new(),
                alias_refs: Vec::new(),
                run_refs: Vec::new(),
                decorator_refs: Vec::new(),
                direct_calls: Vec::new(),
                entries: Vec::new(),
            };
            collect_file(&mut file, &module, &expr_offsets, &def_offsets);
            add_path_entries(&mut file);
            files.push(file);
        }
        Project {
            root: root.to_path_buf(),
            files,
        }
    }

    fn source(&self, rel: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|file| file.rel == rel)
            .map(|file| file.source.as_str())
    }

    fn file(&self, rel: &str) -> Option<&FileModel> {
        self.files.iter().find(|file| file.rel == rel)
    }

    /// Distinct names for one kind/category, in deterministic name order.
    fn entries(&self, kind: &str, category: &str) -> Vec<&NameEntry> {
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        for file in &self.files {
            for entry in &file.entries {
                if entry.kind == kind
                    && entry.category == category
                    && seen.insert(entry.name.clone())
                {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
    }

    /// Every declaration for one kind/category, in deterministic source order.
    fn declarations(&self, kind: &str, category: &str) -> Vec<&NameEntry> {
        let mut entries = Vec::new();
        for file in &self.files {
            for entry in &file.entries {
                if entry.kind == kind && entry.category == category {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|a, b| {
            (a.file.as_str(), a.line, a.name.as_str()).cmp(&(
                b.file.as_str(),
                b.line,
                b.name.as_str(),
            ))
        });
        entries
    }

    fn proposal(&self) -> Proposal {
        let mut proposal = Proposal::default();
        for kind in CONVENTION_KINDS {
            let mut categories = Vec::new();
            for category in CONVENTION_CATEGORIES {
                let entries = self.entries(kind, category);
                if entries.is_empty() {
                    continue;
                }
                let mut counts: BTreeMap<NamingStyle, usize> = BTreeMap::new();
                for entry in &entries {
                    *counts.entry(entry.style).or_insert(0) += 1;
                }
                let total = entries.len();
                let dominant = dominant_style(&counts, total);
                let outliers = match dominant {
                    Some(dominant) => entries
                        .iter()
                        .filter(|entry| entry.style != dominant)
                        .map(|entry| Outlier {
                            name: entry.name.clone(),
                            style: entry.style,
                            file: entry.file.clone(),
                            line: entry.line,
                        })
                        .collect(),
                    None => Vec::new(),
                };
                let mut counts: Vec<StyleCount> = counts
                    .into_iter()
                    .map(|(style, count)| StyleCount { style, count })
                    .collect();
                counts.sort_by(|a, b| b.count.cmp(&a.count).then(a.style.cmp(&b.style)));
                if let Some(dominant) = dominant {
                    let file_or_directory = category == "files" || category == "directories";
                    if dominant != NamingStyle::Other
                        && !(file_or_directory && dominant == NamingStyle::KebabCase)
                    {
                        proposal
                            .naming
                            .insert(format!("{kind}.{category}"), dominant);
                    }
                }
                categories.push(CategoryProfile {
                    category,
                    total,
                    counts,
                    dominant,
                    outliers,
                });
            }
            if !categories.is_empty() {
                proposal.kinds.push(KindProfile {
                    kind: kind.to_string(),
                    categories,
                });
            }
        }
        proposal
    }
}

fn dominant_style(counts: &BTreeMap<NamingStyle, usize>, total: usize) -> Option<NamingStyle> {
    if total < 2 {
        return None;
    }
    let (style, count) = counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)))?;
    if *count * 2 <= total {
        return None;
    }
    let second = counts
        .iter()
        .filter(|(other, _)| *other != style)
        .map(|(_, count)| *count)
        .max()
        .unwrap_or(0);
    (*count > second).then_some(*style)
}

fn kind_for_path(rel: &str) -> Option<String> {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.first().copied() {
        Some("composables") => Some("composables".to_string()),
        Some("models") => {
            let kind = parts.get(1)?;
            if MODEL_KINDS.contains(kind) {
                Some(format!("models.{kind}"))
            } else {
                None
            }
        }
        Some("executors") => Some("executors".to_string()),
        Some("connectors") => Some("connectors".to_string()),
        Some("api") => Some("api".to_string()),
        _ => None,
    }
}

fn parse_file(
    source: &str,
    filename: &str,
) -> Option<(ast::ModModule, HashSet<usize>, HashSet<usize>)> {
    match rustpython_parser::parse_module_with_templates(source, filename) {
        Ok(parsed) => match parsed.module {
            ast::Mod::Module(module) => Some((module, HashSet::new(), HashSet::new())),
            _ => None,
        },
        Err(_) => match crate::run_syntax::parse_hydro_module(source, filename) {
            Ok((module, _templates, syntax)) => {
                Some((module, syntax.expr_offsets, syntax.def_offsets))
            }
            Err(_) => None,
        },
    }
}

fn collect_file(
    file: &mut FileModel,
    module: &ast::ModModule,
    expr_offsets: &HashSet<usize>,
    def_offsets: &HashSet<usize>,
) {
    for statement in &module.body {
        match statement {
            ast::Stmt::FunctionDef(function) => collect_function(
                file,
                function.name.as_str(),
                function.range,
                function.returns.as_deref(),
                &function.body,
                def_offsets,
            ),
            ast::Stmt::AsyncFunctionDef(function) => collect_function(
                file,
                function.name.as_str(),
                function.range,
                function.returns.as_deref(),
                &function.body,
                def_offsets,
            ),
            ast::Stmt::ClassDef(class) => {
                if let Some(span) =
                    definition_name_span(&file.source, class.range, "class", class.name.as_str())
                {
                    let (line, _) = line_col(&file.source, usize::from(span.start()));
                    file.classes.push(ClassInfo {
                        name: class.name.to_string(),
                        span,
                        line,
                    });
                }
            }
            _ => {}
        }
    }
    collect_bindings(file, &module.body);

    let mut refs = RefCollector::default();
    for statement in &module.body {
        refs.visit_stmt(statement.clone());
    }
    file.name_refs = refs.names;
    file.alias_refs = refs.aliases;

    let mut runs = RunCollector {
        offsets: expr_offsets,
        refs: Vec::new(),
    };
    for statement in &module.body {
        runs.visit_stmt(statement.clone());
    }
    file.run_refs = runs.refs;

    let mut decorators = DecoratorCollector::default();
    for statement in &module.body {
        decorators.visit_stmt(statement.clone());
    }
    file.decorator_refs = decorators.refs;

    for statement in &module.body {
        match statement {
            ast::Stmt::FunctionDef(function) => {
                collect_direct_calls(file, Some(function.name.as_str()), &function.body);
            }
            ast::Stmt::AsyncFunctionDef(function) => {
                collect_direct_calls(file, Some(function.name.as_str()), &function.body);
            }
            ast::Stmt::ClassDef(class) => {
                for statement in &class.body {
                    if let ast::Stmt::FunctionDef(function) = statement {
                        collect_direct_calls(file, Some(function.name.as_str()), &function.body);
                    }
                }
            }
            _ => collect_direct_calls(file, None, std::slice::from_ref(statement)),
        }
    }

    collect_entries(file);
}

fn collect_function(
    file: &mut FileModel,
    name: &str,
    range: TextRange,
    returns: Option<&ast::Expr>,
    body: &[ast::Stmt],
    def_offsets: &HashSet<usize>,
) {
    let Some(span) = definition_name_span(&file.source, range, "def", name) else {
        return;
    };
    let (line, col) = line_col(&file.source, usize::from(span.start()));
    let (_, end_col) = line_col(&file.source, usize::from(span.end()));
    let run_local = def_offsets.contains(&usize::from(range.start()));
    file.functions.push(FunctionInfo {
        name: name.to_string(),
        span,
        line,
        col,
        end_col,
        return_annotation: returns.map(|annotation| source_text(&file.source, annotation.range())),
        args_end: signature_colon(&file.source, range, body),
        public: !name.starts_with('_') && !run_local,
        returns_value: body_returns_value(body),
    });
}

/// Whether a function body contains `return <value>` outside nested scopes.
fn body_returns_value(statements: &[ast::Stmt]) -> bool {
    statements.iter().any(|statement| match statement {
        ast::Stmt::Return(statement) => statement.value.is_some(),
        ast::Stmt::FunctionDef(_) | ast::Stmt::AsyncFunctionDef(_) | ast::Stmt::ClassDef(_) => {
            false
        }
        ast::Stmt::If(statement) => {
            body_returns_value(&statement.body) || body_returns_value(&statement.orelse)
        }
        ast::Stmt::For(statement) => {
            body_returns_value(&statement.body) || body_returns_value(&statement.orelse)
        }
        ast::Stmt::AsyncFor(statement) => {
            body_returns_value(&statement.body) || body_returns_value(&statement.orelse)
        }
        ast::Stmt::While(statement) => {
            body_returns_value(&statement.body) || body_returns_value(&statement.orelse)
        }
        ast::Stmt::With(statement) => body_returns_value(&statement.body),
        ast::Stmt::AsyncWith(statement) => body_returns_value(&statement.body),
        ast::Stmt::Match(statement) => statement
            .cases
            .iter()
            .any(|case| body_returns_value(&case.body)),
        ast::Stmt::Try(statement) => {
            body_returns_value(&statement.body)
                || statement.handlers.iter().any(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    body_returns_value(&handler.body)
                })
                || body_returns_value(&statement.orelse)
                || body_returns_value(&statement.finalbody)
        }
        ast::Stmt::TryStar(statement) => {
            body_returns_value(&statement.body)
                || statement.handlers.iter().any(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    body_returns_value(&handler.body)
                })
                || body_returns_value(&statement.orelse)
                || body_returns_value(&statement.finalbody)
        }
        _ => false,
    })
}

/// Byte offset of the `:` that ends a function signature.
///
/// Only a function without a return annotation uses this insertion point, so
/// the final colon of the header is exactly the place before which
/// ` -> Type` belongs.
fn signature_colon(source: &str, range: TextRange, body: &[ast::Stmt]) -> usize {
    let start = usize::from(range.start());
    let end = body
        .first()
        .map(|statement| usize::from(statement.range().start()))
        .unwrap_or_else(|| usize::from(range.end()))
        .min(source.len());
    let header = source.get(start..end).unwrap_or("").trim_end();
    start + header.rfind(':').unwrap_or(header.len())
}

fn source_text(source: &str, range: TextRange) -> String {
    source
        .get(usize::from(range.start())..usize::from(range.end()))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn collect_bindings(file: &mut FileModel, statements: &[ast::Stmt]) {
    for statement in statements {
        match statement {
            ast::Stmt::Assign(assign) => {
                let constant = is_constant_value(&assign.value);
                for target in &assign.targets {
                    push_target(file, target, constant);
                }
            }
            ast::Stmt::AnnAssign(assign) => push_target(file, &assign.target, false),
            ast::Stmt::AugAssign(assign) => push_target(file, &assign.target, false),
            ast::Stmt::For(statement) => {
                push_target(file, &statement.target, false);
                collect_bindings(file, &statement.body);
                collect_bindings(file, &statement.orelse);
            }
            ast::Stmt::AsyncFor(statement) => {
                push_target(file, &statement.target, false);
                collect_bindings(file, &statement.body);
                collect_bindings(file, &statement.orelse);
            }
            ast::Stmt::While(statement) => {
                collect_bindings(file, &statement.body);
                collect_bindings(file, &statement.orelse);
            }
            ast::Stmt::If(statement) => {
                collect_bindings(file, &statement.body);
                collect_bindings(file, &statement.orelse);
            }
            ast::Stmt::With(statement) => collect_bindings(file, &statement.body),
            ast::Stmt::AsyncWith(statement) => collect_bindings(file, &statement.body),
            ast::Stmt::Try(statement) => {
                collect_bindings(file, &statement.body);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_bindings(file, &handler.body);
                }
                collect_bindings(file, &statement.orelse);
                collect_bindings(file, &statement.finalbody);
            }
            ast::Stmt::TryStar(statement) => {
                collect_bindings(file, &statement.body);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_bindings(file, &handler.body);
                }
                collect_bindings(file, &statement.orelse);
                collect_bindings(file, &statement.finalbody);
            }
            ast::Stmt::ClassDef(class) => collect_bindings(file, &class.body),
            _ => {}
        }
    }
}

fn push_target(file: &mut FileModel, target: &ast::Expr, constant: bool) {
    let ast::Expr::Name(name) = target else {
        return;
    };
    let span = name.range;
    let (line, _) = line_col(&file.source, usize::from(span.start()));
    file.bindings.push(Binding {
        name: name.id.to_string(),
        span,
        category: if constant {
            BindingCategory::Constant
        } else {
            BindingCategory::Variable
        },
        line,
    });
}

fn is_constant_value(expression: &ast::Expr) -> bool {
    match expression {
        ast::Expr::Constant(constant) => !matches!(constant.value, ast::Constant::Ellipsis),
        ast::Expr::UnaryOp(unary) => is_constant_value(&unary.operand),
        ast::Expr::Tuple(tuple) => tuple.elts.iter().all(is_constant_value),
        ast::Expr::List(list) => list.elts.iter().all(is_constant_value),
        ast::Expr::Set(set) => set.elts.iter().all(is_constant_value),
        ast::Expr::Dict(dict) => {
            dict.keys.iter().flatten().all(is_constant_value)
                && dict.values.iter().all(is_constant_value)
        }
        _ => false,
    }
}

fn collect_entries(file: &mut FileModel) {
    let Some(kind) = file.kind.clone() else {
        return;
    };
    for function in &file.functions {
        if function.public && kind == "composables" {
            file.entries.push(NameEntry {
                kind: kind.clone(),
                category: "functions",
                name: function.name.clone(),
                style: NamingStyle::classify(&function.name),
                file: file.rel.clone(),
                source_file: Some(file.rel.clone()),
                line: function.line,
                span: Some(function.span),
                display: file.display.clone(),
            });
        }
    }
    for class in &file.classes {
        if kind.starts_with("models.") {
            file.entries.push(NameEntry {
                kind: kind.clone(),
                category: "classes",
                name: class.name.clone(),
                style: NamingStyle::classify(&class.name),
                file: file.rel.clone(),
                source_file: Some(file.rel.clone()),
                line: class.line,
                span: Some(class.span),
                display: file.display.clone(),
            });
        }
    }
    for binding in &file.bindings {
        let category = match binding.category {
            BindingCategory::Variable => "variables",
            BindingCategory::Constant => "constants",
        };
        file.entries.push(NameEntry {
            kind: kind.clone(),
            category,
            name: binding.name.clone(),
            style: NamingStyle::classify(&binding.name),
            file: file.rel.clone(),
            source_file: Some(file.rel.clone()),
            line: binding.line,
            span: Some(binding.span),
            display: file.display.clone(),
        });
    }
}

fn add_path_entries(file: &mut FileModel) {
    let Some(kind) = file.kind.clone() else {
        return;
    };
    let parts: Vec<&str> = file.rel.split('/').collect();
    let root_depth = if kind.starts_with("models.") { 2 } else { 1 };
    if parts.len() <= root_depth {
        return;
    }
    for index in root_depth..parts.len() - 1 {
        let name = parts[index];
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let directory = parts[..=index].join("/");
        file.entries.push(NameEntry {
            kind: kind.clone(),
            category: "directories",
            name: name.to_string(),
            style: NamingStyle::classify(name),
            file: directory.clone(),
            source_file: None,
            line: 1,
            span: None,
            display: file.display.clone(),
        });
    }
    let file_name = parts.last().copied().unwrap_or("");
    let stem = crate::source_ext::strip_source_suffix(file_name).unwrap_or(file_name);
    if stem != "__init__" {
        file.entries.push(NameEntry {
            kind,
            category: "files",
            name: stem.to_string(),
            style: NamingStyle::classify(stem),
            file: file.rel.clone(),
            source_file: None,
            line: 1,
            span: None,
            display: file.display.clone(),
        });
    }
}

fn definition_name_span(
    source: &str,
    range: TextRange,
    keyword: &str,
    name: &str,
) -> Option<TextRange> {
    let start = usize::from(range.start());
    let end = usize::from(range.end()).min(source.len());
    let text = source.get(start..end)?;
    let keyword_at = start + text.find(keyword)?;
    let after_keyword = keyword_at + keyword.len();
    let rest = source.get(after_keyword..end)?;
    let name_start = after_keyword + (rest.len() - rest.trim_start().len());
    let name_end = name_start + name.len();
    if source.get(name_start..name_end)? == name {
        Some(TextRange::new(
            TextSize::from(name_start as u32),
            TextSize::from(name_end as u32),
        ))
    } else {
        None
    }
}
// ---------------------------------------------------------------------------
// AST collectors
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RefCollector {
    names: Vec<NameRef>,
    aliases: Vec<AliasRef>,
}

impl Visitor for RefCollector {
    fn visit_expr_name(&mut self, node: ast::ExprName) {
        self.names.push(NameRef {
            id: node.id.to_string(),
            span: node.range,
            kind: RefKind::Name,
        });
        self.generic_visit_expr_name(node);
    }

    fn visit_expr_attribute(&mut self, node: ast::ExprAttribute) {
        let end = usize::from(node.range.end());
        let start = end.saturating_sub(node.attr.as_str().len());
        self.names.push(NameRef {
            id: node.attr.to_string(),
            span: TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32)),
            kind: RefKind::Attribute,
        });
        self.generic_visit_expr_attribute(node);
    }

    fn visit_stmt_import_from(&mut self, node: ast::StmtImportFrom) {
        for alias in &node.names {
            let start = usize::from(alias.range.start());
            let name = alias.name.as_str();
            if !name.is_empty() && name != "*" {
                self.aliases.push(AliasRef {
                    id: name.to_string(),
                    span: TextRange::new(
                        TextSize::from(start as u32),
                        TextSize::from((start + name.len()) as u32),
                    ),
                });
            }
            if let Some(asname) = alias.asname.as_ref() {
                let end = usize::from(alias.range.end());
                let name_end = start + name.len();
                let asname_start = end.saturating_sub(asname.as_str().len());
                if asname_start >= name_end {
                    self.aliases.push(AliasRef {
                        id: asname.to_string(),
                        span: TextRange::new(
                            TextSize::from(asname_start as u32),
                            TextSize::from(end as u32),
                        ),
                    });
                }
            }
        }
        self.generic_visit_stmt_import_from(node);
    }
}

struct RunCollector<'a> {
    offsets: &'a HashSet<usize>,
    refs: Vec<AddressRef>,
}
impl Visitor for RunCollector<'_> {
    fn visit_expr(&mut self, node: ast::Expr) {
        if let ast::Expr::Await(await_expr) = &node {
            let start = usize::from(await_expr.range.start());
            if self.offsets.contains(&start) {
                if let Some(address) = run_address(&await_expr.value) {
                    self.refs.push(address);
                }
                self.generic_visit_expr(node);
                return;
            }
        }
        self.generic_visit_expr(node);
    }
}

#[derive(Default)]
struct DecoratorCollector {
    refs: Vec<AddressRef>,
}

impl Visitor for DecoratorCollector {
    fn visit_stmt_function_def(&mut self, node: ast::StmtFunctionDef) {
        collect_decorators(&node.decorator_list, &mut self.refs);
        self.generic_visit_stmt_function_def(node);
    }

    fn visit_stmt_async_function_def(&mut self, node: ast::StmtAsyncFunctionDef) {
        collect_decorators(&node.decorator_list, &mut self.refs);
        self.generic_visit_stmt_async_function_def(node);
    }

    fn visit_stmt_class_def(&mut self, node: ast::StmtClassDef) {
        collect_decorators(&node.decorator_list, &mut self.refs);
        self.generic_visit_stmt_class_def(node);
    }
}

fn collect_decorators(decorators: &[ast::Expr], refs: &mut Vec<AddressRef>) {
    for decorator in decorators {
        let target = match decorator {
            ast::Expr::Call(call) => &call.func,
            other => other,
        };
        if let Some(address) = address_components(target) {
            refs.push(AddressRef {
                address: address.0,
                components: address.1,
            });
        }
    }
}

fn run_address(value: &ast::Expr) -> Option<AddressRef> {
    let call = leftmost_call(value)?;
    let (address, components) = address_components(&call.func)?;
    Some(AddressRef {
        address,
        components,
    })
}

fn leftmost_call(value: &ast::Expr) -> Option<&ast::ExprCall> {
    match value {
        ast::Expr::Call(call) => leftmost_call(&call.func).or(Some(call)),
        ast::Expr::Attribute(attribute) => leftmost_call(&attribute.value),
        ast::Expr::Subscript(subscript) => leftmost_call(&subscript.value),
        _ => None,
    }
}

fn address_components(expression: &ast::Expr) -> Option<(String, Vec<(String, TextRange)>)> {
    match expression {
        ast::Expr::Name(name) => {
            Some((name.id.to_string(), vec![(name.id.to_string(), name.range)]))
        }
        ast::Expr::Attribute(attribute) => {
            let (prefix, mut components) = address_components(&attribute.value)?;
            let end = usize::from(attribute.range.end());
            let start = end.saturating_sub(attribute.attr.as_str().len());
            components.push((
                attribute.attr.to_string(),
                TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32)),
            ));
            Some((format!("{prefix}.{}", attribute.attr), components))
        }
        _ => None,
    }
}

fn collect_direct_calls(file: &mut FileModel, caller: Option<&str>, body: &[ast::Stmt]) {
    let mut collector = CallCollector::default();
    for statement in body {
        collector.visit_stmt(statement.clone());
    }
    for callee in collector.calls {
        file.direct_calls.push((caller.map(str::to_string), callee));
    }
}

#[derive(Default)]
struct CallCollector {
    calls: Vec<String>,
}

impl Visitor for CallCollector {
    fn visit_expr_call(&mut self, node: ast::ExprCall) {
        if let ast::Expr::Name(name) = node.func.as_ref() {
            self.calls.push(name.id.to_string());
        }
        self.generic_visit_expr_call(node);
    }
}

// ---------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------

fn check_naming(
    project: &Project,
    config: &ConventionConfig,
    registry: &Registry,
    findings: &mut Vec<Finding>,
) {
    let severity = config.rule_severity(ConventionRule::Naming);
    if severity == Severity::Off {
        return;
    }
    for (key, style) in &config.naming {
        let Some((kind, category)) = key.rsplit_once('.') else {
            continue;
        };
        let entries = project.declarations(kind, category);
        let existing: BTreeSet<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        for entry in entries {
            if entry.style == *style {
                continue;
            }
            let new_name = NamingStyle::normalize(&entry.name, *style);
            let collision = new_name == entry.name || existing.contains(new_name.as_str());
            let (line, col, end_col) = entry
                .span
                .and_then(|span| {
                    project.source(&entry.file).map(|source| {
                        let (line, col) = line_col(source, usize::from(span.start()));
                        let (_, end_col) = line_col(source, usize::from(span.end()));
                        (line, col, end_col)
                    })
                })
                .unwrap_or((entry.line, 1, 1));
            let mut message = format!(
                "`{}` is {} but `{}`/`{}` requires {}",
                entry.name,
                entry.style.as_str(),
                kind,
                category,
                style.as_str()
            );
            let mut help = if collision {
                format!(
                    "rename it to `{new_name}` manually; that name already exists in this category"
                )
            } else {
                format!("rename it to `{new_name}`")
            };
            if entry.source_file.is_none() {
                help.push_str(" (a file or directory rename is not applied automatically)");
            }
            let mut suggestions = if collision {
                Vec::new()
            } else {
                rename_suggestions(project, entry, &new_name, registry)
            };
            if suggestions.is_empty() {
                if let Some(suggestion) =
                    report_only_suggestion(project, entry, &new_name, "rename manually")
                {
                    suggestions.push(suggestion);
                }
            }
            if entry.span.is_some()
                && !collision
                && !suggestions.iter().any(|suggestion| suggestion.applicable)
            {
                message.push_str(" (no machine-applicable reference set)");
            }
            findings.push(Finding {
                rule: ConventionRule::Naming,
                severity,
                diagnostic: Diagnostic::new(&entry.display, line, col, message)
                    .with_code(convention_codes::NAMING)
                    .with_span(end_col)
                    .with_help(help),
                suggestions,
            });
        }
    }
}

fn rename_suggestions(
    project: &Project,
    entry: &NameEntry,
    new_name: &str,
    registry: &Registry,
) -> Vec<Suggestion> {
    let mut suggestions = Vec::new();
    let Some(source_file) = entry.source_file.as_deref() else {
        return suggestions;
    };
    // A function whose name matches its file stem owns the file shorthand
    // address. Renaming only the function would silently remove that address,
    // so the fix stays manual (the file has to be renamed with it).
    if entry.category == "functions" && file_stem(&entry.file) == Some(entry.name.as_str()) {
        return suggestions;
    }
    if let Some(span) = entry.span {
        if let Some(suggestion) = suggestion_at(
            project,
            source_file,
            span,
            new_name,
            true,
            "rename the declaration",
        ) {
            push_suggestion(&mut suggestions, suggestion);
        }
    }
    match entry.category {
        "functions" => {
            if let Some(file) = project.file(source_file) {
                for reference in &file.name_refs {
                    if reference.id == entry.name && reference.kind == RefKind::Name {
                        if let Some(suggestion) = suggestion_at(
                            project,
                            source_file,
                            reference.span,
                            new_name,
                            true,
                            "rename a same-file use",
                        ) {
                            push_suggestion(&mut suggestions, suggestion);
                        }
                    }
                }
            }
            for file in &project.files {
                for reference in &file.run_refs {
                    if composable_matches(project, registry, &reference.address, entry) {
                        if let Some((_, span)) = reference.components.last() {
                            if let Some(suggestion) = suggestion_at(
                                project,
                                &file.rel,
                                *span,
                                new_name,
                                true,
                                "rename the run-call address",
                            ) {
                                push_suggestion(&mut suggestions, suggestion);
                            }
                        }
                    }
                }
                for reference in &file.decorator_refs {
                    if decorator_matches(project, registry, &reference.address, entry) {
                        if let Some((_, span)) = reference.components.last() {
                            if let Some(suggestion) = suggestion_at(
                                project,
                                &file.rel,
                                *span,
                                new_name,
                                true,
                                "rename the decorator address",
                            ) {
                                push_suggestion(&mut suggestions, suggestion);
                            }
                        }
                    }
                }
            }
        }
        "classes" => {
            for file in &project.files {
                for reference in &file.name_refs {
                    if reference.id == entry.name {
                        if let Some(suggestion) = suggestion_at(
                            project,
                            &file.rel,
                            reference.span,
                            new_name,
                            true,
                            "rename a reference",
                        ) {
                            push_suggestion(&mut suggestions, suggestion);
                        }
                    }
                }
                for alias in &file.alias_refs {
                    if alias.id == entry.name {
                        if let Some(suggestion) = suggestion_at(
                            project,
                            &file.rel,
                            alias.span,
                            new_name,
                            true,
                            "rename an import alias",
                        ) {
                            push_suggestion(&mut suggestions, suggestion);
                        }
                    }
                }
            }
        }
        "variables" | "constants" => {
            if let Some(file) = project.file(source_file) {
                for reference in &file.name_refs {
                    if reference.id == entry.name && reference.kind == RefKind::Name {
                        if let Some(suggestion) = suggestion_at(
                            project,
                            source_file,
                            reference.span,
                            new_name,
                            true,
                            "rename a same-file use",
                        ) {
                            push_suggestion(&mut suggestions, suggestion);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    suggestions
}

fn suggestion_at(
    project: &Project,
    file: &str,
    span: TextRange,
    replacement: &str,
    applicable: bool,
    reason: &str,
) -> Option<Suggestion> {
    let source = project.source(file)?;
    let (line, col) = line_col(source, usize::from(span.start()));
    let (_, end_col) = line_col(source, usize::from(span.end()));
    Some(Suggestion {
        line,
        col,
        end_col,
        start: usize::from(span.start()),
        end: usize::from(span.end()),
        text: replacement.to_string(),
        replacement: Some(replacement.to_string()),
        file: Some(file.to_string()),
        confidence: if applicable { 1.0 } else { 0.0 },
        applicable,
        reason: reason.to_string(),
        kind: SuggestionKind::Convention,
    })
}

fn report_only_suggestion(
    project: &Project,
    entry: &NameEntry,
    replacement: &str,
    reason: &str,
) -> Option<Suggestion> {
    if let (Some(file), Some(span)) = (entry.source_file.as_deref(), entry.span) {
        return suggestion_at(project, file, span, replacement, false, reason);
    }
    Some(Suggestion {
        line: entry.line.max(1),
        col: 1,
        end_col: 1,
        start: 0,
        end: 0,
        text: replacement.to_string(),
        replacement: Some(replacement.to_string()),
        file: Some(entry.file.clone()),
        confidence: 0.0,
        applicable: false,
        reason: reason.to_string(),
        kind: SuggestionKind::Convention,
    })
}

fn push_suggestion(suggestions: &mut Vec<Suggestion>, suggestion: Suggestion) {
    if suggestions.iter().any(|existing| {
        existing.file == suggestion.file
            && existing.start == suggestion.start
            && existing.end == suggestion.end
            && existing.replacement == suggestion.replacement
    }) {
        return;
    }
    suggestions.push(suggestion);
}

fn composable_matches(
    project: &Project,
    registry: &Registry,
    address: &str,
    entry: &NameEntry,
) -> bool {
    let Ok(composable) = registry.resolve(address) else {
        return false;
    };
    composable_path_matches(project, composable, &entry.file, entry.line)
}

fn decorator_matches(
    project: &Project,
    registry: &Registry,
    address: &str,
    entry: &NameEntry,
) -> bool {
    let Ok(composable) = registry.resolve_decorator(address) else {
        return false;
    };
    composable_path_matches(project, composable, &entry.file, entry.line)
}

fn composable_path_matches(
    project: &Project,
    composable: &Composable,
    rel: &str,
    line: u32,
) -> bool {
    composable.line == line && same_file(&project.root, &composable.file, rel)
}

fn same_file(root: &Path, path: &Path, rel: &str) -> bool {
    let expected = root.join(rel);
    match (fs::canonicalize(path), fs::canonicalize(&expected)) {
        (Ok(left), Ok(right)) => left == right,
        _ => path.ends_with(rel),
    }
}

fn check_unused_composables(
    project: &Project,
    config: &ConventionConfig,
    registry: &Registry,
    findings: &mut Vec<Finding>,
) {
    let severity = config.rule_severity(ConventionRule::UnusedComposable);
    if severity == Severity::Off {
        return;
    }
    let composables = distinct_composables(registry);
    if composables.is_empty() {
        return;
    }
    let mut used: HashSet<(String, u32, u32)> = HashSet::new();
    for file in &project.files {
        for reference in &file.run_refs {
            if let Ok(composable) = registry.resolve(&reference.address) {
                used.insert(composable_key(&project.root, composable));
            }
        }
        for reference in &file.decorator_refs {
            if let Ok(composable) = registry.resolve_decorator(&reference.address) {
                used.insert(composable_key(&project.root, composable));
            }
        }
        for (caller, callee) in &file.direct_calls {
            if caller.as_deref() == Some(callee.as_str()) {
                continue;
            }
            if let Some(composable) = composables.iter().find(|composable| {
                composable.function == callee.as_str()
                    && same_file(&project.root, &composable.file, &file.rel)
            }) {
                used.insert(composable_key(&project.root, composable));
            }
        }
    }
    for composable in composables {
        if used.contains(&composable_key(&project.root, composable)) {
            continue;
        }
        let display = composable.file.to_string_lossy().into_owned();
        findings.push(Finding {
            rule: ConventionRule::UnusedComposable,
            severity,
            diagnostic: Diagnostic::new(
                &display,
                composable.line,
                composable.col,
                format!(
                    "composable `{}` is never referenced by the project",
                    composable.address
                ),
            )
            .with_code(convention_codes::UNUSED_COMPOSABLE)
            .with_span(composable.end_col)
            .with_help(
                "call it with `run` from an executor/connector, use it as a decorator, or remove it",
            ),
            suggestions: Vec::new(),
        });
    }
}

fn distinct_composables(registry: &Registry) -> Vec<&Composable> {
    let mut by_definition: BTreeMap<(String, u32, u32), &Composable> = BTreeMap::new();
    for composable in registry.all() {
        let key = (
            composable.file.to_string_lossy().into_owned(),
            composable.line,
            composable.col,
        );
        // Prefer the full `<namespace>.<function>` address over the file
        // shorthand when a function provides both.
        by_definition
            .entry(key)
            .and_modify(|existing| {
                let full = format!(".{}", composable.function);
                if !existing.address.ends_with(&full) && composable.address.ends_with(&full) {
                    *existing = composable;
                }
            })
            .or_insert(composable);
    }
    let mut composables: Vec<&Composable> = by_definition.into_values().collect();
    composables.sort_by(|a, b| a.address.cmp(&b.address));
    composables
}

fn composable_key(root: &Path, composable: &Composable) -> (String, u32, u32) {
    let path = fs::canonicalize(&composable.file).unwrap_or_else(|_| composable.file.clone());
    let path = path
        .strip_prefix(fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
        .map(Path::to_path_buf)
        .unwrap_or(path);
    (
        path.to_string_lossy().into_owned(),
        composable.line,
        composable.col,
    )
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct SignatureShape {
    params: Vec<(u8, Option<String>, bool)>,
    returns: Option<String>,
}

fn signature_shape(composable: &Composable) -> SignatureShape {
    SignatureShape {
        params: composable
            .signature
            .params
            .iter()
            .map(|param| {
                (
                    param_kind_code(param.kind),
                    param.annotation.clone(),
                    param.has_default,
                )
            })
            .collect(),
        returns: composable.signature.return_annotation.clone(),
    }
}

fn param_kind_code(kind: ParamKind) -> u8 {
    match kind {
        ParamKind::PosOnly => 0,
        ParamKind::Positional => 1,
        ParamKind::VarArg => 2,
        ParamKind::KwOnly => 3,
        ParamKind::KwArg => 4,
    }
}

fn shape_is_annotated(composable: &Composable) -> bool {
    composable.signature.return_annotation.is_some()
        || composable
            .signature
            .params
            .iter()
            .any(|param| param.annotation.is_some())
}

fn check_duplicate_signatures(
    config: &ConventionConfig,
    registry: &Registry,
    findings: &mut Vec<Finding>,
) {
    let severity = config.rule_severity(ConventionRule::DuplicateSignature);
    if severity == Severity::Off {
        return;
    }
    let composables = distinct_composables(registry);
    let mut groups: BTreeMap<SignatureShape, Vec<&Composable>> = BTreeMap::new();
    for composable in composables {
        if shape_is_annotated(composable) {
            groups
                .entry(signature_shape(composable))
                .or_default()
                .push(composable);
        }
    }
    for mut group in groups.into_values() {
        if group.len() < 2 {
            continue;
        }
        group.sort_by(|a, b| a.address.cmp(&b.address));
        let first = group[0];
        for composable in group.iter().skip(1) {
            let exact = composable
                .signature
                .params
                .iter()
                .map(|param| param.name.as_str())
                .eq(first
                    .signature
                    .params
                    .iter()
                    .map(|param| param.name.as_str()));
            let display = composable.file.to_string_lossy().into_owned();
            let mut help = format!(
                "merge the two composables or give `{}` a different signature",
                composable.address
            );
            if !exact {
                help.push_str("; the parameter names differ");
            }
            findings.push(Finding {
                rule: ConventionRule::DuplicateSignature,
                severity,
                diagnostic: Diagnostic::new(
                    &display,
                    composable.line,
                    composable.col,
                    format!(
                        "composable `{}` {} `{}`",
                        composable.address,
                        if exact {
                            "duplicates the signature of"
                        } else {
                            "nearly duplicates the signature of"
                        },
                        first.address
                    ),
                )
                .with_code(convention_codes::DUPLICATE_SIGNATURE)
                .with_span(composable.end_col)
                .with_help(help),
                suggestions: Vec::new(),
            });
        }
    }
}

fn check_layer_skips(
    project: &Project,
    config: &ConventionConfig,
    registry: &Registry,
    findings: &mut Vec<Finding>,
) {
    let severity = config.rule_severity(ConventionRule::LayerSkip);
    if severity == Severity::Off {
        return;
    }
    for file in &project.files {
        if file.role.allows(Role::Composables) {
            continue;
        }
        let source = &file.source;
        for reference in &file.run_refs {
            if registry.resolve(&reference.address).is_err() {
                continue;
            }
            let Some((_, span)) = reference.components.last() else {
                continue;
            };
            let (line, col) = line_col(source, usize::from(span.start()));
            let (_, end_col) = line_col(source, usize::from(span.end()));
            findings.push(Finding {
                rule: ConventionRule::LayerSkip,
                severity,
                diagnostic: Diagnostic::new(
                    &file.display,
                    line,
                    col,
                    format!(
                        "`{}` may not call composable `{}` directly",
                        file.role.name(),
                        reference.address
                    ),
                )
                .with_code(convention_codes::LAYER_SKIP)
                .with_span(end_col)
                .with_help(match file.role {
                    Role::Api => {
                        "route the call through `connectors/`; api -> connectors -> executors -> composables"
                    }
                    Role::Models => {
                        "models may depend only on themselves and the standard library"
                    }
                    _ => "follow the documented dependency direction",
                }),
                suggestions: Vec::new(),
            });
        }
    }
}

fn check_return_annotations(
    project: &Project,
    config: &ConventionConfig,
    findings: &mut Vec<Finding>,
) {
    let severity = config.rule_severity(ConventionRule::ReturnAnnotation);
    if severity == Severity::Off {
        return;
    }
    for file in &project.files {
        if file.kind.as_deref() != Some("composables") {
            continue;
        }
        let functions: Vec<&FunctionInfo> = file
            .functions
            .iter()
            .filter(|function| function.public)
            .collect();
        let annotated: Vec<&FunctionInfo> = functions
            .iter()
            .copied()
            .filter(|function| function.return_annotation.is_some())
            .collect();
        let missing: Vec<&FunctionInfo> = functions
            .iter()
            .copied()
            .filter(|function| function.return_annotation.is_none())
            .collect();
        if annotated.is_empty() || missing.is_empty() {
            continue;
        }
        let mut distinct: BTreeSet<&str> = BTreeSet::new();
        for function in &annotated {
            if let Some(annotation) = &function.return_annotation {
                distinct.insert(annotation.as_str());
            }
        }
        let namespace = namespace_of(&file.rel);
        let example = annotated[0];
        for function in missing {
            let mut suggestions = Vec::new();
            if function.returns_value && distinct.len() == 1 {
                let annotation = distinct.first().copied().unwrap_or("");
                if !annotation.is_empty() && !annotation.contains('\n') {
                    if let Some(suggestion) = suggestion_at(
                        project,
                        &file.rel,
                        TextRange::empty(TextSize::from(function.args_end as u32)),
                        &format!(" -> {annotation}"),
                        true,
                        "copy the namespace's single return annotation",
                    ) {
                        suggestions.push(suggestion);
                    }
                }
            }
            findings.push(Finding {
                rule: ConventionRule::ReturnAnnotation,
                severity,
                diagnostic: Diagnostic::new(
                    &file.display,
                    function.line,
                    function.col,
                    format!(
                        "public composable `{}` has no return annotation but other functions in `{namespace}` do",
                        function.name
                    ),
                )
                .with_code(convention_codes::RETURN_ANNOTATION)
                .with_span(function.end_col)
                .with_help(format!(
                    "annotate every public composable in `{namespace}` or leave all unannotated; `{}` uses `-> {}`",
                    example.name,
                    example.return_annotation.as_deref().unwrap_or("?")
                )),
                suggestions,
            });
        }
    }
}

fn namespace_of(rel: &str) -> String {
    let relative = rel.strip_prefix("composables/").unwrap_or(rel);
    relative
        .strip_suffix(".hy")
        .or_else(|| relative.strip_suffix(".py"))
        .unwrap_or(relative)
        .replace('/', ".")
}

fn file_stem(rel: &str) -> Option<&str> {
    let name = rel.rsplit('/').next()?;
    crate::source_ext::strip_source_suffix(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_and_normalizes_names() {
        assert_eq!(NamingStyle::classify("login_user"), NamingStyle::SnakeCase);
        assert_eq!(NamingStyle::classify("LoginUser"), NamingStyle::PascalCase);
        assert_eq!(
            NamingStyle::classify("MAX_RETRIES"),
            NamingStyle::UpperSnakeCase
        );
        assert_eq!(NamingStyle::classify("loginUser"), NamingStyle::CamelCase);
        assert_eq!(NamingStyle::classify("my-file"), NamingStyle::KebabCase);
        assert_eq!(NamingStyle::classify("Max_Retries"), NamingStyle::Other);
        assert_eq!(
            NamingStyle::normalize("LoginUser", NamingStyle::SnakeCase),
            "login_user"
        );
        assert_eq!(
            NamingStyle::normalize("HTTPResponse", NamingStyle::SnakeCase),
            "http_response"
        );
        assert_eq!(
            NamingStyle::normalize("__init__", NamingStyle::SnakeCase),
            "__init__"
        );
    }

    #[test]
    fn config_keys_are_validated() {
        let mut config = ConventionConfig::default();
        config
            .insert("composables.functions", "snake_case")
            .expect("naming key");
        config
            .insert("severity.unused_composable", "note")
            .expect("severity key");
        assert_eq!(
            config.naming_style("composables", "functions"),
            Some(NamingStyle::SnakeCase)
        );
        assert_eq!(
            config.rule_severity(ConventionRule::UnusedComposable),
            Severity::Note
        );
        assert!(config
            .insert("models.classes.functions", "snake_case")
            .is_err());
        assert!(config.insert("severity.nope", "warn").is_err());
        assert!(config.insert("composables.functions", "hard").is_err());
    }

    #[test]
    fn a_strict_majority_is_required() {
        let mut counts = BTreeMap::new();
        counts.insert(NamingStyle::SnakeCase, 2);
        counts.insert(NamingStyle::PascalCase, 1);
        assert_eq!(dominant_style(&counts, 3), Some(NamingStyle::SnakeCase));

        let mut tie = BTreeMap::new();
        tie.insert(NamingStyle::SnakeCase, 1);
        tie.insert(NamingStyle::PascalCase, 1);
        assert_eq!(dominant_style(&tie, 2), None);

        let mut single = BTreeMap::new();
        single.insert(NamingStyle::SnakeCase, 1);
        assert_eq!(dominant_style(&single, 1), None);
    }
}
