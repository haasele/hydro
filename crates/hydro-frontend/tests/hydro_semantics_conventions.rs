//! Hydro Semantics HS4: deterministic conventions (`docs/HYDRO_SEMANTICS.md`).
//!
//! These tests pin the proposal (exact counts/outliers, no confidence numbers),
//! the "only `hydro.toml` is enforced" contract, the severity matrix, the
//! closed-world graph rules and the `--fix` round trip.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use hydro_frontend::{
    apply_convention_suggestions, check_conventions, check_conventions_with_config,
    parse_hydro_toml, suggest_conventions, write_conventions, ConventionConfig, ConventionRule,
    NamingStyle, Severity,
};

fn temp_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hydro-hs4-{}-{name}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create project");
    for (relative, source) in files {
        write(&root, relative, source);
    }
    root
}

fn write(root: &Path, relative: &str, source: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    fs::write(path, source).expect("write source");
}

fn toml(conventions: &str) -> String {
    format!(
        "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n\n[types]\nmode = \"none\"\n\n[app]\nentry = \"executors.main\"\n\n{conventions}"
    )
}

fn base_files(
    conventions: &str,
    composables: &[(&str, &str)],
    entry: &str,
) -> Vec<(String, String)> {
    let mut files = vec![
        ("hydro.toml".to_string(), toml(conventions)),
        ("executors/main.py".to_string(), entry.to_string()),
    ];
    for (name, source) in composables {
        files.push((format!("composables/{name}"), source.to_string()));
    }
    files
}

fn project(name: &str, conventions: &str, composables: &[(&str, &str)], entry: &str) -> PathBuf {
    let files = base_files(conventions, composables, entry);
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect();
    temp_project(name, &refs)
}

#[test]
fn proposal_reports_exact_counts_and_outliers() {
    let root = temp_project(
        "proposal",
        &[
            (
                "hydro.toml",
                "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n",
            ),
            (
                "composables/one.py",
                "def first():\n    return 1\n\ndef second():\n    return 2\n\ndef Third():\n    return 3\n",
            ),
            (
                "composables/two.py",
                "def fourth():\n    return 4\n\nMAX_RETRIES = 2\nmaxRetries = 3\n",
            ),
            ("executors/main.py", "print(run one.first())\n"),
        ],
    );
    let proposal = suggest_conventions(&root);
    let functions = proposal
        .kinds
        .iter()
        .find(|kind| kind.kind == "composables")
        .and_then(|kind| kind.categories.iter().find(|c| c.category == "functions"))
        .expect("composables.functions profile");
    assert_eq!(functions.total, 4);
    assert_eq!(functions.dominant, Some(NamingStyle::SnakeCase));
    assert_eq!(
        functions
            .counts
            .iter()
            .map(|count| (count.style, count.count))
            .collect::<Vec<_>>(),
        vec![(NamingStyle::SnakeCase, 3), (NamingStyle::PascalCase, 1)]
    );
    assert_eq!(functions.outliers.len(), 1);
    assert_eq!(functions.outliers[0].name, "Third");
    assert_eq!(functions.outliers[0].style, NamingStyle::PascalCase);
    assert_eq!(
        proposal.naming_style("composables", "functions"),
        Some(NamingStyle::SnakeCase)
    );

    let rendered = proposal.render();
    assert!(rendered.contains("snake_case 3"), "{rendered}");
    assert!(rendered.contains("pascal_case 1"), "{rendered}");
    assert!(rendered.contains("outlier: Third"), "{rendered}");
    assert!(!rendered.contains('%'), "no fake percentages: {rendered}");
    assert!(
        !rendered.contains("confidence"),
        "no fake confidence numbers: {rendered}"
    );

    let table = proposal.to_toml();
    assert!(
        table.contains("composables.functions = \"snake_case\""),
        "{table}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_single_sample_or_tie_is_not_proposed() {
    let root = temp_project(
        "tie",
        &[
            ("hydro.toml", "[project]\nname = \"demo\"\n"),
            ("composables/one.py", "def First():\n    return 1\n"),
            ("composables/two.py", "def second():\n    return 2\n"),
        ],
    );
    let proposal = suggest_conventions(&root);
    assert!(
        proposal.naming_style("composables", "functions").is_none(),
        "{:?}",
        proposal.naming
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn enforcement_comes_only_from_hydro_toml() {
    let root = project(
        "enforce",
        "",
        &[("auth.py", "def LoginUser():\n    return 1\n")],
        "print(run auth.LoginUser())\n",
    );
    let report = check_conventions(&root).expect("check without conventions");
    assert!(report.is_empty(), "{:?}", report.findings);

    write(
        &root,
        "hydro.toml",
        &toml("[conventions]\ncomposables.functions = \"snake_case\"\n"),
    );
    let report = check_conventions(&root).expect("check with conventions");
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, ConventionRule::Naming);
    assert_eq!(
        report.findings[0].diagnostic.code,
        hydro_frontend::conventions::convention_codes::NAMING
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn checking_from_a_subdirectory_uses_the_project_root() {
    let root = project(
        "subdir",
        "[conventions]\ncomposables.functions = \"snake_case\"\n",
        &[("auth.py", "def LoginUser():\n    return 1\n")],
        "print(run auth.LoginUser())\n",
    );
    let report = check_conventions(&root.join("composables")).expect("check from subdirectory");
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert!(report.findings[0]
        .diagnostic
        .file
        .ends_with("composables/auth.py"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn severity_matrix_for_naming() {
    let cases = [
        ("off", 0, false, false),
        ("note", 1, false, false),
        ("warn", 1, false, true),
        ("error", 1, true, true),
    ];
    for (severity, count, fails, fails_deny) in cases {
        let root = project(
            &format!("severity-{severity}"),
            &format!(
                "[conventions]\ncomposables.functions = \"snake_case\"\nseverity.naming = \"{severity}\"\n"
            ),
            &[("auth.py", "def LoginUser():\n    return 1\n")],
            "print(run auth.LoginUser())\n",
        );
        let report = check_conventions(&root).expect("check");
        assert_eq!(report.findings.len(), count, "{severity}: {report:?}");
        assert_eq!(report.fails(false), fails, "{severity}");
        assert_eq!(report.fails(true), fails_deny, "{severity}");
        if count == 1 {
            assert_eq!(
                report.findings[0].severity,
                Severity::parse(severity).expect("severity")
            );
        }
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn dead_composables_are_detected_and_referenced_ones_are_not() {
    let root = project(
        "unused",
        "[conventions]\nseverity.unused_composable = \"warn\"\n",
        &[
            ("used.py", "def used():\n    return 1\n"),
            ("dead.py", "def dead():\n    return 2\n"),
            ("decorators/retry.py", "def retry(fn):\n    return fn\n"),
            ("auth.py", "@decorators.retry\ndef login():\n    return 3\n"),
        ],
        "print(run used())\nprint(run auth.login())\n",
    );
    let report = check_conventions(&root).expect("check");
    let messages = report
        .findings
        .iter()
        .map(|finding| finding.diagnostic.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(messages.contains("dead.dead"), "{messages}");
    assert!(!messages.contains("used"), "{messages}");
    assert!(!messages.contains("auth.login"), "{messages}");
    assert!(!messages.contains("decorators.retry"), "{messages}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn layer_skipping_calls_are_exact_and_default_to_error() {
    let root = temp_project(
        "layer-skip",
        &[
            (
                "hydro.toml",
                &toml("[conventions]\ncomposables.functions = \"snake_case\"\n"),
            ),
            ("composables/auth.py", "def login():\n    return 1\n"),
            ("executors/main.py", "print(run auth.login())\n"),
            ("connectors/flow.py", "print(run auth.login())\n"),
            ("api/http.py", "print(run auth.login())\n"),
        ],
    );
    let report = check_conventions(&root).expect("check");
    let skips: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.rule == ConventionRule::LayerSkip)
        .collect();
    assert_eq!(skips.len(), 1, "{:?}", report.findings);
    assert_eq!(skips[0].severity, Severity::Error);
    assert_eq!(
        skips[0].diagnostic.code,
        hydro_frontend::conventions::convention_codes::LAYER_SKIP
    );
    assert!(skips[0].diagnostic.file.ends_with("api/http.py"));
    assert!(report.fails(false));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn duplicate_and_near_duplicate_signatures_are_reported() {
    let root = project(
        "duplicate",
        "[conventions]\nseverity.duplicate_signature = \"warn\"\nseverity.unused_composable = \"off\"\n",
        &[
            (
                "a.py",
                "def load_user(user_id: int) -> str:\n    return ''\n",
            ),
            (
                "b.py",
                "def fetch_user(user_id: int) -> str:\n    return ''\n",
            ),
            ("c.py", "def other_user(uid: int) -> str:\n    return ''\n"),
        ],
        "print(run a.load_user(1))\nprint(run b.fetch_user(1))\nprint(run c.other_user(1))\n",
    );
    let report = check_conventions(&root).expect("check");
    let duplicates: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.rule == ConventionRule::DuplicateSignature)
        .collect();
    assert_eq!(duplicates.len(), 2, "{:?}", report.findings);
    let messages = duplicates
        .iter()
        .map(|finding| finding.diagnostic.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(messages.contains("duplicates the signature"), "{messages}");
    assert!(
        messages.contains("nearly duplicates the signature"),
        "{messages}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn inconsistent_return_annotations_are_reported_and_fixable() {
    let root = project(
        "returns",
        "[conventions]\nseverity.return_annotation = \"warn\"\nseverity.unused_composable = \"off\"\n",
        &[(
            "auth.py",
            "def login() -> str:\n    return 'x'\n\ndef logout():\n    return 'x'\n",
        )],
        "print(run auth.login())\nprint(run auth.logout())\n",
    );
    let report = check_conventions(&root).expect("check");
    let findings: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.rule == ConventionRule::ReturnAnnotation)
        .collect();
    assert_eq!(findings.len(), 1, "{:?}", report.findings);
    assert!(findings[0].diagnostic.message.contains("logout"));
    assert_eq!(findings[0].suggestions.len(), 1);

    let written = apply_convention_suggestions(&root, &report.suggestions()).expect("apply");
    assert_eq!(written, 1);
    let fixed = fs::read_to_string(root.join("composables/auth.py")).expect("read");
    assert!(fixed.contains("def logout() -> str:"), "{fixed}");
    let after = check_conventions(&root).expect("recheck");
    assert!(
        after
            .findings
            .iter()
            .all(|finding| finding.rule != ConventionRule::ReturnAnnotation),
        "{:?}",
        after.findings
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn fix_round_trip_renames_definition_and_run_call() {
    let root = project(
        "fix",
        "[conventions]\ncomposables.functions = \"snake_case\"\nseverity.unused_composable = \"off\"\n",
        &[("auth.py", "def LoginUser():\n    return 1\n")],
        "print(run auth.LoginUser())\n",
    );
    let report = check_conventions(&root).expect("check");
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert!(
        report.findings[0]
            .suggestions
            .iter()
            .filter(|suggestion| suggestion.applicable)
            .count()
            >= 2,
        "definition and call site must both be fixable: {:?}",
        report.findings[0].suggestions
    );
    let written = apply_convention_suggestions(&root, &report.suggestions()).expect("apply");
    assert_eq!(written, 2);
    let composable = fs::read_to_string(root.join("composables/auth.py")).expect("read");
    let entry = fs::read_to_string(root.join("executors/main.py")).expect("read");
    assert!(composable.contains("def login_user():"), "{composable}");
    assert!(entry.contains("run auth.login_user()"), "{entry}");
    let after = check_conventions(&root).expect("recheck");
    assert!(after.is_empty(), "{:?}", after.findings);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn proposal_can_be_written_and_preserves_severity() {
    let root = temp_project(
        "write",
        &[
            (
                "hydro.toml",
                &toml("[conventions]\nseverity.naming = \"error\"\n"),
            ),
            (
                "composables/one.py",
                "def first():\n    return 1\n\ndef second():\n    return 2\n",
            ),
            (
                "composables/two.py",
                "def third():\n    return 3\n\ndef fourth():\n    return 4\n",
            ),
        ],
    );
    let proposal = suggest_conventions(&root);
    write_conventions(&root, &proposal).expect("write");
    let config_source = fs::read_to_string(root.join("hydro.toml")).expect("read");
    assert!(
        config_source.contains("composables.functions = \"snake_case\""),
        "{config_source}"
    );
    assert!(
        config_source.contains("severity.naming = \"error\""),
        "{config_source}"
    );
    let parsed = parse_hydro_toml(&config_source, "hydro.toml").expect("valid config");
    let conventions = parsed.conventions.expect("conventions table");
    assert_eq!(
        conventions.naming_style("composables", "functions"),
        Some(NamingStyle::SnakeCase)
    );
    assert_eq!(
        conventions.rule_severity(ConventionRule::Naming),
        Severity::Error
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn file_names_use_underscores_and_are_reported_when_configured() {
    let root = temp_project(
        "files",
        &[
            (
                "hydro.toml",
                &toml("[conventions]\ncomposables.files = \"snake_case\"\n"),
            ),
            ("composables/one_name.py", "def one():\n    return 1\n"),
            ("composables/two_name.py", "def two():\n    return 2\n"),
            ("composables/bad-name.py", "def bad():\n    return 3\n"),
        ],
    );
    let proposal = suggest_conventions(&root);
    let files = proposal
        .kinds
        .iter()
        .find(|kind| kind.kind == "composables")
        .and_then(|kind| kind.categories.iter().find(|c| c.category == "files"))
        .expect("files profile");
    assert_eq!(files.dominant, Some(NamingStyle::SnakeCase));
    assert_eq!(files.outliers[0].name, "bad-name");
    assert_eq!(
        proposal.naming_style("composables", "files"),
        Some(NamingStyle::SnakeCase)
    );

    let report = check_conventions(&root).expect("check");
    let naming: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.rule == ConventionRule::Naming)
        .collect();
    assert_eq!(naming.len(), 1, "{:?}", report.findings);
    assert!(naming[0].diagnostic.message.contains("bad-name"));
    assert!(naming[0]
        .diagnostic
        .help
        .as_deref()
        .is_some_and(|help| help.contains("not applied automatically")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn model_class_names_are_enforced_per_kind() {
    let root = temp_project(
        "model-classes",
        &[
            (
                "hydro.toml",
                &toml(
                    "[conventions]\nmodels.classes.classes = \"pascal_case\"\nseverity.unused_composable = \"off\"\n",
                ),
            ),
            (
                "models/classes/user_profile.py",
                "class user_profile:\n    def name(self) -> str:\n        return ''\n",
            ),
            ("executors/main.py", "print(1)\n"),
        ],
    );
    let report = check_conventions(&root).expect("check");
    let naming: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.rule == ConventionRule::Naming)
        .collect();
    assert_eq!(naming.len(), 1, "{:?}", report.findings);
    assert!(naming[0].diagnostic.message.contains("user_profile"));
    assert!(naming[0]
        .suggestions
        .iter()
        .any(|suggestion| suggestion.applicable));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn checking_an_explicit_config_and_empty_section() {
    let root = temp_project(
        "explicit",
        &[
            ("hydro.toml", &toml("[conventions]\n")),
            ("composables/dead.py", "def dead():\n    return 1\n"),
            ("executors/main.py", "print(1)\n"),
        ],
    );
    let report = check_conventions(&root).expect("empty conventions");
    assert!(report.is_empty(), "{:?}", report.findings);

    let mut config = ConventionConfig::default();
    config
        .insert("severity.unused_composable", "warning")
        .expect_err("warning is not a documented severity");
    config
        .insert("severity.unused_composable", "warn")
        .expect("severity");
    let report = check_conventions_with_config(&root, &config);
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    assert_eq!(report.findings[0].rule, ConventionRule::UnusedComposable);
    assert!(!report.fails(false));
    assert!(report.fails(true));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn invalid_conventions_config_is_a_0506_diagnostic() {
    for (source, expected) in [
        (
            "[conventions]\ncomposables.functions = \"hard\"\n",
            "unknown naming style",
        ),
        (
            "[conventions]\nmodels.classes.functions = \"snake_case\"\n",
            "unknown convention kind/category",
        ),
        (
            "[conventions]\nseverity.nope = \"warn\"\n",
            "unknown convention rule",
        ),
        (
            "[conventions]\nseverity.naming = \"warning\"\n",
            "unknown severity",
        ),
    ] {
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
                .all(|diagnostic| diagnostic.code == "HYD0506"),
            "{diagnostics:?}"
        );
    }
}

#[test]
fn valid_models_and_executor_keys_are_accepted() {
    let config = parse_hydro_toml(
        "[conventions]\nmodels.classes.classes = \"pascal_case\"\nexecutors.variables = \"snake_case\"\nseverity.layer_skip = \"off\"\nunused_composable = \"note\"\n",
        "hydro.toml",
    )
    .expect("valid conventions");
    let conventions = config.conventions.expect("conventions");
    assert_eq!(
        conventions.naming_style("models.classes", "classes"),
        Some(NamingStyle::PascalCase)
    );
    assert_eq!(
        conventions.rule_severity(ConventionRule::LayerSkip),
        Severity::Off
    );
    assert_eq!(
        conventions.rule_severity(ConventionRule::UnusedComposable),
        Severity::Note
    );
}
