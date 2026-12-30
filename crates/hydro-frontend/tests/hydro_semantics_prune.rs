//! HS5: reachability, report determinism, opt-outs and Python-compatible
//! invariance for graph-based dead-code pruning.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use hydro_frontend::{
    check_file_with_options, compile_project, compile_project_with_options, CompileOptions,
    PrunedReport,
};
use hydro_ir::Program;

fn temp_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hydro-hs5-{}-{name}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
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

fn hydro_toml(extra: &str) -> String {
    format!(
        "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n\n[types]\nmode = \"none\"\n\n[app]\nentry = \"executors.main\"\n{extra}"
    )
}

fn function_names(program: &Program) -> BTreeSet<String> {
    program
        .functions
        .iter()
        .map(|function| function.name.clone())
        .collect()
}

fn report(root: &Path) -> PrunedReport {
    PrunedReport::read(&root.join(".hydro/graphs/pruned.json")).expect("pruned report")
}

fn removed_names(report: &PrunedReport) -> BTreeSet<String> {
    report
        .removed
        .iter()
        .map(|entry| entry.name.clone())
        .collect()
}

#[test]
fn direct_calls_keep_reachable_and_remove_unused() {
    let root = temp_project(
        "direct",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "composables/calc.py",
                "def used(value):\n    return value + 1\n\ndef unused(value):\n    return value - 1\n",
            ),
            ("executors/main.py", "print(run calc.used(4))\n"),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    assert!(names.contains("composables.calc.used"), "{names:?}");
    assert!(!names.contains("composables.calc.unused"), "{names:?}");
    let report = report(&root);
    assert!(report
        .kept
        .iter()
        .any(|entry| entry.name == "composables.calc.used" && entry.reason == "reachable"));
    assert!(report
        .removed
        .iter()
        .any(|entry| { entry.name == "composables.calc.unused" && entry.reason == "unreachable" }));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn decorators_dunders_and_all_stay() {
    let root = temp_project(
        "decorators",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "composables/decorators/retry.py",
                "def retry(function):\n    return function\n",
            ),
            (
                "composables/auth.py",
                "__all__ = [\"exported\"]\n\n@decorators.retry\ndef login():\n    return 1\n\ndef exported():\n    return 2\n\ndef __helper__():\n    return 3\n\ndef unused():\n    return 4\n",
            ),
            (
                "helpers_starred.py",
                "__all__ = [\"star_exported\", \"star_extra\"]\n\ndef star_exported():\n    return 10\n\ndef star_extra():\n    return 20\n\ndef unlisted():\n    return 30\n",
            ),
            (
                "helpers_plain.py",
                "__all__ = [\"hidden\"]\n\ndef hidden():\n    return 40\n",
            ),
            (
                "executors/main.py",
                "from helpers_starred import *\n\nprint(star_exported())\nprint(run auth.login())\n",
            ),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    for kept in [
        "composables.auth.login",
        "composables.decorators.retry.retry",
        "helpers_starred.star_exported",
        "helpers_starred.star_extra",
    ] {
        assert!(names.contains(kept), "missing {kept}: {names:?}");
    }
    for removed in [
        "composables.auth.exported",
        "composables.auth.__helper__",
        "composables.auth.unused",
        "helpers_starred.unlisted",
        "helpers_plain.hidden",
    ] {
        assert!(
            !names.contains(removed),
            "unexpectedly kept {removed}: {names:?}"
        );
    }
    let report = report(&root);
    assert!(report
        .kept
        .iter()
        .any(|entry| entry.name == "composables.auth.login" && entry.reason == "decorator"));
    for name in [
        "helpers_starred.star_exported",
        "helpers_starred.star_extra",
    ] {
        assert!(report
            .kept
            .iter()
            .any(|entry| entry.name == name && entry.reason == "__all__"));
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn class_dunder_stays_only_when_class_is_reachable() {
    let root = temp_project(
        "class-dunder",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "models/classes/widget.py",
                "class Widget:\n    def __init__(self, value):\n        self.value = value\n    def __repr__(self):\n        return str(self.value)\n\nclass Dead:\n    def __init__(self):\n        pass\n    def __repr__(self):\n        return 'dead'\n",
            ),
            (
                "executors/main.py",
                "from models.classes.widget import Widget\nprint(Widget(3))\n",
            ),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    assert!(names.contains("models.classes.widget.Widget.__init__"));
    assert!(names.contains("models.classes.widget.Widget.__repr__"));
    assert!(
        !names.contains("models.classes.widget.Dead.__init__"),
        "{names:?}"
    );
    assert!(
        !names.contains("models.classes.widget.Dead.__repr__"),
        "{names:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn class_instantiation_keeps_all_methods_and_unused_class_is_pruned() {
    let root = temp_project(
        "classes",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "models/classes/widget.py",
                "\
class Widget:
    def __init__(self, value):
        self.value = value
    def used(self):
        return self.value
    def still_kept(self):
        return self.value * 2

class Unused:
    def alpha(self):
        return 1
    def beta(self):
        return self.alpha() + 1
",
            ),
            (
                "executors/main.py",
                "from models.classes.widget import Widget\n\nitem = Widget(3)\nprint(item.used())\n",
            ),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    for method in [
        "models.classes.widget.Widget.__init__",
        "models.classes.widget.Widget.used",
        "models.classes.widget.Widget.still_kept",
    ] {
        assert!(
            names.contains(method),
            "instantiable class method lost: {method}"
        );
    }
    assert!(
        !names.contains("models.classes.widget.Unused.beta"),
        "unused class method was kept: {names:?}"
    );
    let report = report(&root);
    assert!(report.removed.iter().any(|entry| {
        entry.name == "models.classes.widget.Unused.alpha" && entry.reason == "unreachable"
    }));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn callbacks_and_address_references_are_uses() {
    let root = temp_project(
        "callbacks",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "composables/callbacks.py",
                "\
def apply(function, value):
    return function(value)

def double(value):
    return value * 2

def process(value):
    return apply(double, value)

def unused():
    return 0
",
            ),
            (
                "composables/strref.py",
                "def anchor():\n    return 1\n\ndef held():\n    return 2\n\ndef gone():\n    return 3\n",
            ),
            (
                "executors/main.py",
                "print(run callbacks.process(5))\nprint(run strref.anchor())\nROUTES = [\"strref.held\"]\n",
            ),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    assert!(names.contains("composables.callbacks.apply"));
    assert!(names.contains("composables.callbacks.double"));
    assert!(names.contains("composables.callbacks.process"));
    assert!(!names.contains("composables.callbacks.unused"));
    assert!(names.contains("composables.strref.held"), "{names:?}");
    assert!(!names.contains("composables.strref.gone"), "{names:?}");
    let report = report(&root);
    assert!(report.kept.iter().any(
        |entry| entry.name == "composables.strref.held" && entry.reason == "address reference"
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn literal_dynamic_access_is_scoped_and_per_function() {
    let root = temp_project(
        "literal-dynamic",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "composables/dyn_literal.py",
                "import shlex\n\ndef split_literal():\n    return getattr(shlex, \"split\")(\"a b\")\n\ndef never_called(name):\n    return getattr(shlex, name)(\"a b\")\n",
            ),
            (
                "composables/dyn_import.py",
                "def split_imported():\n    mod = __import__(\"shlex\")\n    return mod.split(\"a b\")\n",
            ),
            (
                "composables/dyn_computed.py",
                "import difflib\n\ndef convert(name):\n    return getattr(difflib, name)\n",
            ),
            (
                "executors/main.py",
                "print(run dyn_literal.split_literal())\nprint(run dyn_import.split_imported())\nprint(run dyn_computed.convert(\"rgb_to_hls\"))\n",
            ),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    for kept in ["shlex.split", "difflib.restore"] {
        assert!(names.contains(kept), "missing {kept}: {names:?}");
    }
    for removed in ["shlex.quote", "composables.dyn_literal.never_called"] {
        assert!(
            !names.contains(removed),
            "unexpectedly kept {removed}: {names:?}"
        );
    }
    let report = report(&root);
    assert!(report.kept.iter().any(|entry| {
        entry.name == "difflib.restore" && entry.reason == "dynamic access keeps module"
    }));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn computed_dynamic_access_keeps_the_module() {
    let root = temp_project(
        "dynamic",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "composables/dyn.py",
                "\
def dynamic_dispatch(obj, name):
    return getattr(obj, name)

def alpha():
    return 1

def beta():
    return 2
",
            ),
            (
                "executors/main.py",
                "print(run dyn.dynamic_dispatch(\"abc\", \"upper\"))\n",
            ),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    for kept in [
        "composables.dyn.dynamic_dispatch",
        "composables.dyn.alpha",
        "composables.dyn.beta",
    ] {
        assert!(names.contains(kept), "dynamic module function lost: {kept}");
    }
    let report = report(&root);
    for kept in ["composables.dyn.alpha", "composables.dyn.beta"] {
        assert!(report
            .kept
            .iter()
            .any(|entry| { entry.name == kept && entry.reason == "dynamic access keeps module" }));
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn unloaded_composable_is_reported_removed_and_report_is_deterministic() {
    let root = temp_project(
        "unloaded",
        &[
            ("hydro.toml", &hydro_toml("")),
            ("composables/entry.py", "def entry():\n    return 1\n"),
            ("composables/unused.py", "def unused():\n    return 2\n"),
            ("executors/main.py", "print(run entry.entry())\n"),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    assert!(names.contains("composables.entry.entry"));
    assert!(!names.contains("composables.unused.unused"));
    let first = fs::read(root.join(".hydro/graphs/pruned.json")).expect("report");
    let parsed = PrunedReport::read(&root.join(".hydro/graphs/pruned.json")).expect("read report");
    assert!(removed_names(&parsed).contains("composables.unused.unused"));
    compile_project(&root).expect("recompile");
    let second = fs::read(root.join(".hydro/graphs/pruned.json")).expect("report");
    assert_eq!(first, second, "pruned report must be deterministic");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn address_occurrence_in_project_files_counts_as_a_use() {
    let root = temp_project(
        "project-reference",
        &[
            ("hydro.toml", &hydro_toml("")),
            ("composables/router.py", "def handler():\n    return 1\n"),
            ("api/routes.py", "ROUTES = [\"router.handler\"]\n"),
            ("executors/main.py", "print(1)\n"),
        ],
    );
    compile_project(&root).expect("compile");
    let report = report(&root);
    assert!(report.kept.iter().any(|entry| {
        entry.name == "composables.router.handler"
            && entry.file == "composables/router.py"
            && entry.reason == "address reference"
    }));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn prune_false_and_config_opt_out_keep_everything() {
    let files = [
        ("hydro.toml", hydro_toml("")),
        (
            "composables/calc.py",
            "def used():\n    return 1\n\ndef unused():\n    return 2\n".to_string(),
        ),
        ("executors/main.py", "print(run calc.used())\n".to_string()),
    ];
    let file_refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, source)| (*path, source.as_str()))
        .collect();
    let root = temp_project("opt-out", &file_refs);
    let pruned = compile_project(&root).expect("default pruned compile");
    assert!(!function_names(&pruned).contains("composables.calc.unused"));
    assert!(root.join(".hydro/graphs/pruned.json").is_file());

    fs::remove_file(root.join(".hydro/graphs/pruned.json")).expect("remove report");
    let options = CompileOptions::default().prune(false);
    let full = compile_project_with_options(&root, &options).expect("unpruned compile");
    assert!(function_names(&full).contains("composables.calc.unused"));
    assert!(!root.join(".hydro/graphs/pruned.json").exists());

    let config_source = hydro_toml("\n[build]\nprune = false\n");
    let config_root = temp_project(
        "config-opt-out",
        &[
            ("hydro.toml", &config_source),
            (
                "composables/calc.py",
                "def used():\n    return 1\n\ndef unused():\n    return 2\n",
            ),
            ("executors/main.py", "print(run calc.used())\n"),
        ],
    );
    let configured = compile_project(&config_root).expect("config compile");
    assert!(function_names(&configured).contains("composables.calc.unused"));
    assert!(!config_root.join(".hydro/graphs/pruned.json").exists());
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(config_root);
}

#[test]
fn python_compatible_mode_ignores_prune() {
    let root = temp_project(
        "python-mode",
        &[
            (
                "helper.py",
                "def used():\n    return 1\n\ndef unused():\n    return 2\n",
            ),
            ("main.py", "from helper import used\nprint(used())\n"),
        ],
    );
    let path = root.join("main.py");
    let base = check_file_with_options(
        &path,
        &CompileOptions {
            types: hydro_frontend::TypeMode::None,
            ..CompileOptions::default()
        },
    )
    .expect("python compile");
    let with_prune = check_file_with_options(
        &path,
        &CompileOptions {
            types: hydro_frontend::TypeMode::None,
            prune: true,
            ..CompileOptions::default()
        },
    )
    .expect("python compile with prune");
    let without_prune = check_file_with_options(
        &path,
        &CompileOptions {
            types: hydro_frontend::TypeMode::None,
            prune: false,
            ..CompileOptions::default()
        },
    )
    .expect("python compile without prune");
    assert_eq!(format!("{base:?}"), format!("{with_prune:?}"));
    assert_eq!(format!("{base:?}"), format!("{without_prune:?}"));
    assert!(function_names(&with_prune).contains("helper.unused"));
    assert!(!root.join(".hydro/graphs/pruned.json").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn stdlib_functions_are_reachable_not_module_wide() {
    let root = temp_project(
        "stdlib-reach",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "executors/main.py",
                "import shlex\nprint(shlex.split(\"a b\"))\n",
            ),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    assert!(names.contains("shlex.<module>"), "{names:?}");
    assert!(names.contains("shlex.split"), "{names:?}");
    assert!(
        !names.contains("shlex.quote"),
        "unreachable stdlib function kept: {names:?}"
    );
    let report = report(&root);
    assert!(report
        .kept
        .iter()
        .any(|entry| entry.name == "shlex.split" && entry.reason == "reachable"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn imported_names_are_roots_for_all_import_forms() {
    let root = temp_project(
        "import-forms",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "helpers.py",
                "__all__ = [\"star_exported\"]\n\ndef alias_target():\n    return 1\n\ndef local_target():\n    return 2\n\ndef try_target():\n    return 3\n\ndef star_exported():\n    return 4\n\ndef star_unlisted():\n    return 5\n\ndef unused():\n    return 6\n",
            ),
            (
                "pkg/__init__.py",
                "",
            ),
            (
                "pkg/helper.py",
                "__all__ = [\"relative_target\"]\n\ndef relative_target():\n    return 7\n\ndef relative_unlisted():\n    return 8\n",
            ),
            (
                "pkg/worker.py",
                "from .helper import relative_target as rel\nfrom helpers import alias_target as alias\n\ndef never_called():\n    from helpers import local_target\n    try:\n        from helpers import try_target\n    except ImportError:\n        try_target = None\n    return alias() + local_target() + try_target() + rel()\n\ntry:\n    from helpers import *\nexcept ImportError:\n    pass\n",
            ),
            ("executors/main.py", "import pkg.worker\n\nprint(\"ok\")\n"),
        ],
    );
    let program = compile_project(&root).expect("compile");
    let names = function_names(&program);
    for kept in [
        "helpers.alias_target",
        "helpers.local_target",
        "helpers.try_target",
        "helpers.star_exported",
        "pkg.helper.relative_target",
    ] {
        assert!(
            names.contains(kept),
            "missing imported target {kept}: {names:?}"
        );
    }
    for removed in [
        "helpers.star_unlisted",
        "helpers.unused",
        "pkg.helper.relative_unlisted",
        "pkg.worker.never_called",
    ] {
        assert!(
            !names.contains(removed),
            "unexpectedly kept {removed}: {names:?}"
        );
    }
    let report = report(&root);
    assert!(report
        .kept
        .iter()
        .any(|entry| entry.name == "helpers.star_exported" && entry.reason == "__all__"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn size_report_is_written_and_deterministic() {
    let root = temp_project(
        "size-report",
        &[
            ("hydro.toml", &hydro_toml("")),
            (
                "composables/calc.py",
                "def used():\n    return 1\n\ndef unused():\n    return 2\n",
            ),
            ("executors/main.py", "print(run calc.used())\n"),
        ],
    );
    compile_project(&root).expect("compile");
    let first = fs::read_to_string(root.join(".hydro/graphs/size.json")).expect("size report");
    assert!(first.contains("\"modules\""), "{first}");
    assert!(first.contains("composables/calc.py"), "{first}");
    assert!(first.contains("\"kept_functions\""), "{first}");
    assert!(first.contains("\"removed_functions\""), "{first}");
    compile_project(&root).expect("recompile");
    let second = fs::read_to_string(root.join(".hydro/graphs/size.json")).expect("size report");
    assert_eq!(first, second);
    let _ = fs::remove_dir_all(root);
}
