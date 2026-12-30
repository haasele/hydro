//! HS3: the runtime execution graph content is identical under JIT and AOT.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hydro_codegen::{compile_object_with_semantics, run_jit};
use hydro_frontend::{compile_project_with_options, CompileOptions};
use hydro_ir::SemanticsMode;

fn temp_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hydro-hs3-modes-{}-{name}-{}",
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
    );
}

fn run_aot(program: &hydro_ir::Program, name: &str) {
    let root = temp_dir(name);
    let object = compile_object_with_semantics(
        program,
        &hydro_codegen::CodegenOptions::default(),
        SemanticsMode::HydroNative,
    )
    .expect("AOT object");
    let object_path = root.join("program.o");
    let executable = root.join("program");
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
    assert!(status.success(), "AOT link failed");
    let status = Command::new(&executable)
        .status()
        .expect("run AOT executable");
    assert!(status.success(), "AOT program failed");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn execution_graph_is_identical_under_jit_and_aot() {
    let root = project("identical");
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
    let jit = fs::read_to_string(&graph_path).expect("JIT graph");

    run_aot(&program, "aot");
    let aot = fs::read_to_string(&graph_path).expect("AOT graph");

    assert_eq!(jit, aot, "JIT and AOT graphs differ");
    assert!(!aot.is_empty());
    assert!(
        aot.contains("\"status\": \"failed\""),
        "the failing run must be recorded:\n{aot}"
    );
    assert!(
        aot.contains("ValueError"),
        "the failure type must be recorded"
    );
    let _ = fs::remove_dir_all(root);
}
