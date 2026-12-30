//! HS2: Hydro-native `run` programs execute identically in the IR interpreter.
//!
//! The program uses asserts, so a semantic difference surfaces as a pending
//! exception and a failed `Interp::run`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hydro_frontend::{check_source, compile_project};
use hydro_interp::{Interp, InterpOptions};
use hydro_ir::SemanticsMode;

fn temp_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hydro-hs2-interp-{}-{name}-{}",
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
fn run_program_matches_under_the_interpreter() {
    let root = temp_dir("run");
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
    let program = compile_project(&root).expect("the application must compile");
    assert!(run_interp(program), "the interpreter raised");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn default_mode_run_identifier_matches_under_the_interpreter() {
    let program = check_source("run = 3\nassert run == 3\n", "default.py").expect("default mode");
    assert!(run_interp(program));
}
