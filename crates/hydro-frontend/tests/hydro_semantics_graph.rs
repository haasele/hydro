//! HS3: static provenance and graph tooling for a multi-layer project.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use hydro_frontend::graphs::{self, ExecutionEvent};
use hydro_frontend::provenance;
use hydro_frontend::{check_file_with_options, check_project, CompileOptions};
use hydro_ir::SemanticsMode;

fn temp_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hydro-hs3-frontend-{}-{name}-{}",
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

#[test]
fn provenance_resolves_every_run_call_with_exact_spans() {
    let root = project("provenance");
    let options = CompileOptions {
        types: hydro_frontend::TypeMode::None,
        semantics: SemanticsMode::HydroNative,
        graph: false,
        prune: true,
    };
    check_file_with_options(&root.join("executors/main.py"), &options).expect("compile");

    let calls =
        provenance::read(&root.join(".hydro/graphs/provenance.json")).expect("provenance.json");
    assert_eq!(calls.len(), 7, "{calls:#?}");

    let greeting = calls
        .iter()
        .find(|call| call.address == "greeting" && call.caller_file == "executors/main.py")
        .expect("greeting call");
    assert_eq!(greeting.kind, "composable");
    assert_eq!(greeting.caller_file, "executors/main.py");
    assert_eq!(greeting.caller_line, 4);
    assert_eq!(greeting.caller_col, 11);
    assert!(greeting.caller_end_col > greeting.caller_col);
    assert_eq!(greeting.callee_file, "composables/greeting.py");
    assert_eq!(greeting.callee_line, 1);
    assert_eq!(greeting.callee_col, 1);
    assert_eq!(greeting.callee_end_line, 2);
    assert!(greeting.callee_end_col > greeting.callee_col);

    let nested = calls
        .iter()
        .find(|call| call.address == "greeting" && call.caller_file == "composables/auth.py")
        .expect("nested greeting call");
    assert_eq!(nested.caller_line, 2);
    assert_eq!(nested.callee_file, "composables/greeting.py");

    let local = calls
        .iter()
        .find(|call| call.kind == "local")
        .expect("run name(): provenance");
    assert_eq!(local.address, "startup");
    assert_eq!(local.caller_file, "executors/main.py");
    assert_eq!(local.callee_file, "executors/main.py");

    // Deterministic: a second compile produces the same bytes.
    let first = fs::read(root.join(".hydro/graphs/provenance.json")).expect("read");
    check_file_with_options(&root.join("executors/main.py"), &options).expect("recompile");
    let second = fs::read(root.join(".hydro/graphs/provenance.json")).expect("read");
    assert_eq!(first, second);

    let source = fs::read_to_string(root.join("executors/main.py")).expect("main source");
    let annotated = provenance::annotate(&source, "executors/main.py", &calls);
    assert!(annotated.contains("# SOURCE: composables/greeting.py"));
    assert!(annotated.contains("# SOURCE: composables/auth.py"));
    assert!(annotated.contains("# SOURCE: composables/network/reuse_tcp.py"));
    // The original file is never rewritten.
    assert_eq!(
        fs::read_to_string(root.join("executors/main.py")).expect("source"),
        source
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_graph_links_to_the_static_graph_with_shared_node_ids() {
    let root = project("link");
    let checked = check_project(&root);
    assert!(
        checked.diagnostics.is_empty(),
        "sample project must be valid: {:?}",
        checked.diagnostics
    );

    let record =
        |event: &str, id: &str, caller: &str, callee: &str, depth: u32, seq: u64| ExecutionEvent {
            event: event.to_string(),
            seq,
            id: id.to_string(),
            address: id.rsplit(':').next().unwrap_or(id).to_string(),
            caller_file: caller.to_string(),
            caller_line: 1,
            caller_col: 1,
            caller_end_line: 1,
            caller_end_col: 20,
            callee_file: callee.to_string(),
            callee_line: 1,
            callee_col: 1,
            callee_end_line: 2,
            callee_end_col: 30,
            depth,
            status: "ok".to_string(),
            error: String::new(),
        };
    let events = vec![
        record(
            "start",
            "executors/main.py:2:11:math.add",
            "executors/main.py",
            "composables/math.py",
            0,
            1,
        ),
        record(
            "end",
            "executors/main.py:2:11:math.add",
            "executors/main.py",
            "composables/math.py",
            0,
            2,
        ),
    ];
    let linked = graphs::write_reports(&root, &checked.graph, &events).expect("reports");
    assert_eq!(linked.nodes, checked.graph.nodes);
    assert!(linked
        .nodes
        .iter()
        .any(|node| node.path == "composables/math.py"));
    assert_eq!(linked.edges.len(), 1);
    assert_eq!(linked.edges[0].from, "executors/main.py");
    assert_eq!(linked.edges[0].to, "composables/math.py");
    assert_eq!(linked.edges[0].calls, 1);

    let first = fs::read(root.join(".hydro/graphs/linked.json")).expect("linked");
    graphs::write_reports(&root, &checked.graph, &events).expect("reports");
    let second = fs::read(root.join(".hydro/graphs/linked.json")).expect("linked");
    assert_eq!(first, second);
    let mermaid = fs::read_to_string(root.join(".hydro/graphs/execution.mmd")).expect("mermaid");
    assert!(mermaid.contains("graph TD"));
    assert!(mermaid.contains("executors/main.py:1"));

    let _ = fs::remove_dir_all(root);
}
