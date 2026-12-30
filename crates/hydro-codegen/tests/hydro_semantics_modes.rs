//! HS2: identical Hydro-native `run` results under JIT and AOT.
//!
//! The program uses asserts, so a mismatch is a non-zero exit code. The AOT
//! object is linked against the runtime static library exactly like `tea build`
//! does; no `libpython` is involved.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hydro_codegen::{compile_object_with_semantics, run_jit};
use hydro_frontend::{check_file_with_options, check_source, compile_project, CompileOptions};
use hydro_ir::SemanticsMode;

fn temp_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hydro-hs2-modes-{}-{name}-{}",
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
        "composables/math.py",
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    );
    write(
        &root,
        "composables/greeting.py",
        "def greeting(name: str) -> str:\n    return 'Hello, ' + name + '!'\n",
    );
    write(
        &root,
        "composables/decorators/retry.py",
        "def retry(fn):\n    return fn\n",
    );
    write(
        &root,
        "composables/auth.py",
        "@decorators.retry\ndef login(name: str) -> str:\n    return run greeting(name)\n",
    );
    write(
        &root,
        "composables/network/reuse_tcp.py",
        "def connect(host: str, port: int = 80) -> str:\n    return host + ':' + str(port)\n",
    );
    write(
        &root,
        "executors/main.py",
        "\
run startup():
    x = run math.add(1, 2)
    assert run math.add(x, 3) == 6

assert run greeting('Hydro') == 'Hello, Hydro!'
assert run greeting('Hydro').upper() == 'HELLO, HYDRO!'
assert run auth.login('a') == 'Hello, a!'
assert run math.add(a=2, b=5) == 7
assert run network.reuse_tcp.connect('localhost') == 'localhost:80'
assert run network.reuse_tcp.connect(host='localhost', port=8080) == 'localhost:8080'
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
    assert_eq!(
        hydro_codegen::aot_artifact_semantics(&object),
        Some(SemanticsMode::HydroNative)
    );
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
fn run_program_is_identical_under_jit_and_aot() {
    let root = project("run");
    let program = compile_project(&root).expect("the application must compile");
    let status = run_jit(&program).expect("JIT");
    assert_eq!(status, 0, "JIT program failed");
    run_aot(&program, "aot");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn default_mode_run_identifier_runs_unchanged() {
    let source = "run = 3\nassert run == 3\nrun += 4\nassert run == 7\n";
    let program = check_source(source, "default.py").expect("default mode");
    assert_eq!(run_jit(&program).expect("JIT"), 0);

    let root = temp_dir("default");
    write(&root, "main.py", source);
    let program = check_file_with_options(&root.join("main.py"), &CompileOptions::default())
        .expect("compile");
    assert_eq!(run_jit(&program).expect("JIT"), 0);
    let _ = fs::remove_dir_all(root);
}
