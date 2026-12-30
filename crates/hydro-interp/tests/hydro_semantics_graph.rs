//! HS3: the runtime execution graph is produced identically by the
//! interpreter, contains nested call depth and failure records, and is
//! disabled by default.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hydro_frontend::graphs;
use hydro_frontend::{compile_project_with_options, CompileOptions};
use hydro_interp::{Interp, InterpOptions};
use hydro_ir::SemanticsMode;

/// The runtime keeps one process-wide module namespace, so these two projects
/// must not initialise their identically named modules concurrently.
static SERIAL: Mutex<()> = Mutex::new(());

fn temp_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hydro-hs3-interp-{}-{name}-{}",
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

fn project(name: &str) -> PathBuf {
    let root = temp_dir(name);
    write(
        &root,
        "hydro.toml",
        "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n\n[types]\nmode = \"none\"\n\n[app]\nentry = \"executors.main\"\n",
    );
    write(
        &root,
        "composables/greeting.py",
        "def greeting(name: str) -> str:\n    return 'Hello, ' + name + '!'\n",
    );
    write(
        &root,
        "composables/auth.py",
        "def login(name: str) -> str:\n    return run greeting(name)\n",
    );
    write(
        &root,
        "composables/network/reuse_tcp.py",
        "def connect(host: str, port: int = 80) -> str:\n    return host + ':' + str(port)\n",
    );
    write(
        &root,
        "composables/math.py",
        "def add(a: int, b: int) -> int:\n    return a + b\n\n\ndef fail() -> int:\n    raise ValueError('nope')\n",
    );
    write(
        &root,
        "executors/main.py",
        "\
run startup():
    print(run math.add(1, 2))

print(run greeting('Hydro'))
print(run auth.login('a'))
print(run network.reuse_tcp.connect(host='localhost', port=8080))
try:
    run math.fail()
except ValueError:
    print('caught')
",
    );
    root
}

fn run_interp(program: hydro_ir::Program) -> bool {
    hydro_runtime::abi::hydro_runtime_init();
    let source_name = program.source_name.clone();
    hydro_runtime::abi::hydro_set_file(source_name.as_ptr(), source_name.len());
    let mut interp = Interp::with_options(
        "__main__",
        InterpOptions {
            semantics: SemanticsMode::HydroNative,
        },
    );
    let id = interp.add_program(Arc::new(program));
    interp.run(&id)
}

#[test]
fn runtime_graph_records_nesting_and_failure() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let root = project("graph");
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
    assert!(run_interp(program.clone()), "the interpreter raised");

    let events = graphs::read_execution(&graph_path).expect("execution.ndjson");
    let starts: Vec<_> = events
        .iter()
        .filter(|event| event.event == "start")
        .collect();
    let ends: Vec<_> = events.iter().filter(|event| event.event == "end").collect();
    assert_eq!(starts.len(), 7, "{events:#?}");
    assert_eq!(ends.len(), 7, "{events:#?}");

    // `run name():` is a top-level run; the nested math call is depth 1.
    let startup = starts
        .iter()
        .find(|event| event.address == "startup")
        .expect("startup start");
    assert_eq!(startup.depth, 0);
    let add = starts
        .iter()
        .find(|event| event.address == "math.add")
        .expect("math.add start");
    assert_eq!(add.depth, 1);
    assert_eq!(add.caller_file, "executors/main.py");
    assert_eq!(add.callee_file, "composables/math.py");

    let nested = starts
        .iter()
        .find(|event| event.address == "greeting" && event.caller_file == "composables/auth.py")
        .expect("nested greeting");
    assert_eq!(nested.depth, 1, "{events:#?}");
    assert_eq!(nested.caller_file, "composables/auth.py");

    let failure_start = starts
        .iter()
        .find(|event| event.address == "math.fail")
        .expect("failure start");
    let failure = ends
        .iter()
        .find(|event| event.id == failure_start.id)
        .expect("failure end");
    assert_eq!(failure.status, "failed");
    assert!(failure.error.contains("ValueError"), "{failure:?}");

    // Every runtime call site id is also in the static provenance map.
    let calls = hydro_frontend::provenance::read(&root.join(".hydro/graphs/provenance.json"))
        .expect("provenance");
    for event in &events {
        assert!(
            calls.iter().any(|call| call.id == event.id),
            "runtime id {} missing from provenance",
            event.id
        );
    }

    // Deterministic ordering: the same program produces the same bytes.
    let first = fs::read_to_string(&graph_path).expect("graph");
    hydro_runtime::test_support::reset_graph_sink(&graph_path.to_string_lossy());
    assert!(run_interp(program), "second interpreter run raised");
    let second = fs::read_to_string(&graph_path).expect("graph");
    assert_eq!(first, second);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn graph_is_disabled_by_default_and_writes_no_file() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let root = project("disabled");
    let graph_path = root.join(".hydro/graphs/execution.ndjson");
    let program = compile_project_with_options(&root, &CompileOptions::default())
        .expect("compile with default options");
    assert!(run_interp(program), "the interpreter raised");
    assert!(
        !graph_path.exists(),
        "the execution graph must stay disabled by default"
    );
    let _ = fs::remove_dir_all(root);
}
