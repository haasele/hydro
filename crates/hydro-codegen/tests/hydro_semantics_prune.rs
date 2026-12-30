//! HS5: soundness oracle against the runtime execution graph, JIT/AOT parity
//! and AOT size regression coverage.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hydro_codegen::{compile_object_with_semantics, run_jit, CodegenOptions};
use hydro_frontend::{
    check_project, compile_project_with_options, graphs, CompileOptions, PrunedReport,
};
use hydro_ir::SemanticsMode;

fn temp_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hydro-hs5-modes-{}-{name}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

fn write(root: &Path, relative: &str, source: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    fs::write(path, source).expect("write source");
}

fn runtime_library() -> PathBuf {
    let mut directory = std::env::current_exe()
        .expect("current exe")
        .parent()
        .map(Path::to_path_buf);
    while let Some(current) = directory {
        let mut candidates: Vec<PathBuf> = [
            current.join("libhydro_runtime.a"),
            current.join("debug").join("libhydro_runtime.a"),
            current.join("release").join("libhydro_runtime.a"),
        ]
        .into_iter()
        .filter(|candidate| candidate.is_file())
        .collect();
        // Prefer the most recently built archive so a stale debug build cannot
        // shadow a fresh release build (or vice versa).
        candidates.sort_by_key(|candidate| {
            candidate
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
        });
        if let Some(candidate) = candidates.pop() {
            return candidate;
        }
        directory = current.parent().map(Path::to_path_buf);
    }
    panic!(
        "build the runtime static library first (`cargo build -p hydro-runtime`); \
         no libhydro_runtime.a was found above the test executable"
    )
}

fn link_and_run(object: &[u8], root: &Path, name: &str) -> (std::process::Output, PathBuf) {
    let object_path = root.join(format!("{name}.o"));
    let executable = root.join(name);
    fs::write(&object_path, object).expect("write object");
    let status = Command::new(std::env::var("CC").unwrap_or_else(|_| "cc".to_string()))
        .arg(&object_path)
        .arg(runtime_library())
        .arg("-o")
        .arg(&executable)
        .arg("-Wl,--export-dynamic")
        .arg("-lpthread")
        .arg("-ldl")
        .arg("-lm")
        .arg("-lz")
        .arg("-lsqlite3")
        .arg("-lexpat")
        .arg("-lbz2")
        .arg("-llzma")
        .arg("-lgdbm")
        .arg("-lgdbm_compat")
        .arg("-lzstd")
        .status()
        .expect("run linker");
    assert!(status.success(), "AOT link failed for {name}");
    let output = Command::new(&executable)
        .output()
        .expect("run AOT executable");
    (output, executable)
}

fn oracle_project() -> PathBuf {
    let root = temp_dir("oracle");
    write(
        &root,
        "hydro.toml",
        "[project]\nname = \"oracle\"\nsemantics = \"hydro\"\n\n[types]\nmode = \"none\"\n\n[app]\nentry = \"executors.main\"\n",
    );
    write(
        &root,
        "composables/decorators/trace.py",
        "def trace(function):\n    return function\n",
    );
    write(
        &root,
        "composables/formatting.py",
        "def wrap(text):\n    return '[' + text + ']'\n\ndef unused_format():\n    return 'dead'\n",
    );
    write(
        &root,
        "composables/greeter.py",
        "@decorators.trace\ndef greet(name):\n    return run formatting.wrap(name)\n",
    );
    write(
        &root,
        "composables/callbacks.py",
        "def double(value):\n    return value * 2\n\ndef apply(function, value):\n    return function(value)\n\ndef process(value):\n    return apply(double, value)\n",
    );
    write(
        &root,
        "composables/dynamic.py",
        "def dispatch(obj, name):\n    return getattr(obj, name)\n\ndef alpha():\n    return 1\n\ndef beta():\n    return 2\n",
    );
    write(
        &root,
        "models/classes/base.py",
        "class Base:\n    def __init__(self, label):\n        self.label = label\n    def describe(self):\n        return 'base:' + self.label\n    def base_only(self):\n        return self.label.upper()\n",
    );
    write(
        &root,
        "models/classes/child.py",
        "from models.classes.base import Base\n\nclass Child(Base):\n    def describe(self):\n        return 'child:' + self.label\n    def child_only(self):\n        return self.describe()\n",
    );
    write(
        &root,
        "executors/main.py",
        "\
from models.classes.child import Child

run startup():
    item = Child('Hydro')
    print(item.describe(), item.base_only(), item.child_only())
    print(run callbacks.process(3))
    print(run dynamic.dispatch('abc', 'upper'))
    print(run greeter.greet('World'))
",
    );
    root
}

fn assert_events_were_kept(root: &Path, events: &[graphs::ExecutionEvent]) {
    let report = PrunedReport::read(&root.join(".hydro/graphs/pruned.json")).expect("report");
    let checked = check_project(root);
    let linked = graphs::LinkedGraph::build(&checked.graph, events);
    let linked_ids: BTreeSet<&str> = linked.nodes.iter().map(|node| node.path.as_str()).collect();
    let kept_files: BTreeSet<&str> = report
        .kept
        .iter()
        .map(|entry| entry.file.as_str())
        .collect();
    let starts: Vec<_> = events
        .iter()
        .filter(|event| event.event == "start")
        .collect();
    assert!(!starts.is_empty(), "execution graph recorded no starts");
    for event in starts {
        assert!(
            linked_ids.contains(event.callee_file.as_str()),
            "runtime callee {} is not a linked static node",
            event.callee_file
        );
        assert!(
            linked_ids.contains(event.caller_file.as_str()),
            "runtime caller {} is not a linked static node",
            event.caller_file
        );
        assert!(
            kept_files.contains(event.callee_file.as_str()),
            "pruned report has no kept function in runtime callee file {}",
            event.callee_file
        );
        let tail = event.address.rsplit('.').next().unwrap_or(&event.address);
        assert!(
            report.kept.iter().any(|entry| {
                entry.file == event.callee_file
                    && (entry.name == event.address
                        || entry.name.ends_with(&format!(".{}", event.address))
                        || entry.name.rsplit('.').next() == Some(tail))
            }),
            "runtime function {} (file {}) was removed by pruning",
            event.address,
            event.callee_file
        );
    }
}

#[test]
fn runtime_graph_oracle_jit_and_aot() {
    let root = oracle_project();
    let graph_path = root.join(".hydro/graphs/execution.ndjson");
    let options = CompileOptions {
        types: hydro_frontend::TypeMode::None,
        semantics: SemanticsMode::HydroNative,
        graph: true,
        prune: true,
    };
    let program =
        compile_project_with_options(&root, &options).expect("the application must compile");
    hydro_runtime::test_support::reset_graph_sink(&graph_path.to_string_lossy());
    assert_eq!(run_jit(&program).expect("JIT"), 0, "JIT program failed");
    let jit_events = graphs::read_execution(&graph_path).expect("JIT execution graph");
    assert_events_were_kept(&root, &jit_events);

    let object = compile_object_with_semantics(
        &program,
        &CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("AOT object");
    let _ = fs::remove_file(&graph_path);
    hydro_runtime::test_support::reset_graph_sink(&graph_path.to_string_lossy());
    let (output, _) = link_and_run(&object, &root, "oracle");
    assert_eq!(
        output.status.code(),
        Some(0),
        "AOT program failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let aot_events = graphs::read_execution(&graph_path).expect("AOT execution graph");
    assert_events_were_kept(&root, &aot_events);
    assert_eq!(
        jit_events, aot_events,
        "JIT and AOT execution graphs must agree"
    );
    let _ = fs::remove_dir_all(root);
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target");
    for entry in fs::read_dir(source).expect("read fixture") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let name = entry.file_name();
        if name == ".hydro" || name == "__pycache__" {
            continue;
        }
        let destination = target.join(&name);
        if path.is_dir() {
            copy_tree(&path, &destination);
        } else {
            fs::copy(&path, &destination).expect("copy fixture file");
        }
    }
}

#[test]
fn pruned_aot_is_smaller_with_identical_output() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/prune_project");
    let root = temp_dir("size");
    copy_tree(&fixture, &root);
    let checked = check_project(&root);
    assert!(
        checked.diagnostics.is_empty(),
        "pruning fixture must pass the layer checker: {:?}",
        checked.diagnostics
    );
    let pruned_program =
        compile_project_with_options(&root, &CompileOptions::default()).expect("pruned compile");
    let full_options = CompileOptions::default().prune(false);
    let full_program = compile_project_with_options(&root, &full_options).expect("full compile");
    assert!(
        pruned_program.functions.len() < full_program.functions.len(),
        "pruning must remove fixture functions"
    );

    let pruned_object = compile_object_with_semantics(
        &pruned_program,
        &CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("pruned object");
    let size_report =
        fs::read_to_string(root.join(".hydro/graphs/size.json")).expect("size report");
    assert!(
        size_report.contains("\"kind\": \"elf-symbols\""),
        "{size_report}"
    );
    assert!(size_report.contains("\"measured\": true"), "{size_report}");
    assert!(
        size_report.contains(&format!("\"object_bytes\": {}", pruned_object.len())),
        "{size_report}"
    );
    let full_object = compile_object_with_semantics(
        &full_program,
        &CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("full object");
    assert!(
        pruned_object.len() < full_object.len(),
        "pruned object {} bytes is not smaller than full {} bytes",
        pruned_object.len(),
        full_object.len()
    );
    assert!(
        full_object.len() - pruned_object.len() > 1024,
        "expected a measurable reduction: pruned {} vs full {}",
        pruned_object.len(),
        full_object.len()
    );
    println!(
        "prune fixture: pruned object {} bytes, full object {} bytes ({} functions vs {})",
        pruned_object.len(),
        full_object.len(),
        pruned_program.functions.len(),
        full_program.functions.len()
    );

    let (pruned_output, _) = link_and_run(&pruned_object, &root, "pruned");
    let (full_output, _) = link_and_run(&full_object, &root, "full");
    assert_eq!(
        pruned_output.status.code(),
        full_output.status.code(),
        "exit codes differ"
    );
    assert_eq!(
        pruned_output.status.code(),
        Some(0),
        "fixture failed: {}",
        String::from_utf8_lossy(&pruned_output.stderr)
    );
    assert_eq!(
        pruned_output.stdout, full_output.stdout,
        "program output differs"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn stdlib_heavy_fixture_shrinks_relative_to_unpruned() {
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/prune_stdlib_project");
    let root = temp_dir("stdlib-size");
    copy_tree(&fixture, &root);
    let checked = check_project(&root);
    assert!(
        checked.diagnostics.is_empty(),
        "stdlib fixture must pass the layer checker: {:?}",
        checked.diagnostics
    );
    let pruned_program =
        compile_project_with_options(&root, &CompileOptions::default()).expect("pruned compile");
    let full_program = compile_project_with_options(&root, &CompileOptions::default().prune(false))
        .expect("full compile");
    assert!(pruned_program.functions.len() < full_program.functions.len());
    let pruned_object = compile_object_with_semantics(
        &pruned_program,
        &CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("pruned object");
    let full_object = compile_object_with_semantics(
        &full_program,
        &CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("full object");
    assert!(
        pruned_object.len() * 100 < full_object.len() * 95,
        "expected at least 5% object reduction: pruned {} vs full {}",
        pruned_object.len(),
        full_object.len()
    );
    println!(
        "stdlib prune fixture: pruned object {} bytes, full object {} bytes ({} vs {} functions)",
        pruned_object.len(),
        full_object.len(),
        pruned_program.functions.len(),
        full_program.functions.len()
    );
    let (pruned_output, _) = link_and_run(&pruned_object, &root, "stdlib_pruned");
    assert_eq!(pruned_output.status.code(), Some(0));
    let _ = fs::remove_dir_all(root);
}

fn assert_fixture_pruned_and_unpruned(
    fixture_name: &str,
    expected_stdout: &str,
    predicate: impl FnOnce(&PrunedReport),
) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests")
        .join(fixture_name);
    let root = temp_dir(fixture_name);
    copy_tree(&fixture, &root);
    let checked = check_project(&root);
    assert!(
        checked.diagnostics.is_empty(),
        "{fixture_name} must pass the layer checker: {:?}",
        checked.diagnostics
    );
    let pruned_program =
        compile_project_with_options(&root, &CompileOptions::default()).expect("pruned compile");
    let report = PrunedReport::read(&root.join(".hydro/graphs/pruned.json")).expect("report");
    predicate(&report);
    let full_program = compile_project_with_options(&root, &CompileOptions::default().prune(false))
        .expect("full compile");
    assert!(
        pruned_program.functions.len() < full_program.functions.len(),
        "{fixture_name}: pruning must still remove unreachable functions"
    );
    let pruned_object = compile_object_with_semantics(
        &pruned_program,
        &CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("pruned object");
    let full_object = compile_object_with_semantics(
        &full_program,
        &CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("full object");
    assert!(
        pruned_object.len() < full_object.len(),
        "{fixture_name}: pruned object {} is not smaller than full {}",
        pruned_object.len(),
        full_object.len()
    );
    let (pruned_output, _) = link_and_run(&pruned_object, &root, "pruned");
    let (full_output, _) = link_and_run(&full_object, &root, "full");
    assert_eq!(
        pruned_output.status.code(),
        full_output.status.code(),
        "{fixture_name}: exit codes differ"
    );
    assert_eq!(
        pruned_output.status.code(),
        Some(0),
        "{fixture_name}: pruned binary failed: {}",
        String::from_utf8_lossy(&pruned_output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&pruned_output.stdout),
        expected_stdout,
        "{fixture_name}: unexpected pruned output"
    );
    assert_eq!(
        pruned_output.stdout, full_output.stdout,
        "{fixture_name}: program output differs"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn imported_private_helper_fixture_runs_identically_pruned_and_unpruned() {
    assert_fixture_pruned_and_unpruned("prune_import_project", "42\n", |report| {
        assert!(
            report
                .kept
                .iter()
                .any(|entry| entry.name == "helper._private_helper"),
            "private helper imported by worker.py must be kept: {:?}",
            report.kept
        );
        assert!(
            report
                .removed
                .iter()
                .any(|entry| entry.name == "helper.unused_helper"),
            "unused helper must be pruned: {:?}",
            report.removed
        );
    });
}

#[test]
fn lazy_stdlib_import_fixture_runs_identically_pruned_and_unpruned() {
    assert_fixture_pruned_and_unpruned("prune_lazy_stdlib_project", "ok:78\n", |report| {
        assert!(
            report
                .kept
                .iter()
                .any(|entry| entry.name == "email.utils._has_surrogates"),
            "lazy email._policybase import must keep email.utils._has_surrogates: {:?}",
            report.kept
        );
        assert!(
            report
                .removed
                .iter()
                .any(|entry| entry.name == "composables.email_probe.unused_probe"),
            "unused project probe must be pruned: {:?}",
            report.removed
        );
    });
}
