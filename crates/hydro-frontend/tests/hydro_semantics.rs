//! Hydro Semantics HS2: `run`, the composable registry and the application
//! entry point (`docs/HYDRO_SEMANTICS.md`).
//!
//! The default (Python-compatible) mode is covered by the hash of every other
//! test in the workspace; these tests pin the Hydro-native behaviour and the
//! guarantee that `run` stays an ordinary identifier outside it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use hydro_frontend::{
    check_file_resolved, check_file_with_options, check_source, compile_project, CompileOptions,
};
use hydro_ir::SemanticsMode;

fn temp_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hydro-hs2-{}-{name}-{}",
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

fn hydro_toml(entry: &str) -> String {
    format!(
        "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n\n[types]\nmode = \"none\"\n\n[app]\nentry = \"{entry}\"\n"
    )
}

fn messages(diagnostics: &[hydro_frontend::Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| match &diagnostic.help {
            Some(help) => format!("{} {help}", diagnostic.message),
            None => diagnostic.message.clone(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn compile(files: &[(&str, &str)]) -> Result<hydro_ir::Program, Vec<hydro_frontend::Diagnostic>> {
    let root = temp_project("project", files);
    let result = compile_project(&root);
    let _ = fs::remove_dir_all(root);
    result
}

#[test]
fn simple_call_nested_namespace_arguments_and_returns() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "composables/auth.py",
            "def login(name: str, times: int = 1) -> str:\n    return name * times\n",
        ),
        (
            "composables/network/reuse_tcp.py",
            "def connect(host: str, port: int = 80) -> str:\n    return host + ':' + str(port)\n",
        ),
        (
            "executors/main.py",
            "print(run auth.login('a', times=2))\nprint(run network.reuse_tcp.connect(host='localhost', port=8080))\n",
        ),
    ]);
    let program = result.expect("the application must compile");
    assert!(!program.functions.is_empty());
}

#[test]
fn repeated_calls_and_nested_run_expressions() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "composables/math.py",
            "def add(a: int, b: int) -> int:\n    return a + b\n",
        ),
        (
            "executors/main.py",
            "x = run math.add(1, 2)\ny = run math.add(run math.add(x, 3), 4)\nprint(y)\n",
        ),
    ]);
    result.expect("nested and repeated run calls must compile");
}

#[test]
fn unknown_namespace_and_composable_are_errors() {
    let unknown_namespace = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        ("executors/main.py", "run nope.fn()\n"),
    ])
    .expect_err("unknown namespace");
    assert!(
        messages(&unknown_namespace).contains("unknown composable namespace `nope`"),
        "{:?}",
        unknown_namespace
    );

    let unknown_composable = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        ("composables/auth.py", "def login():\n    return 1\n"),
        ("executors/main.py", "run auth.nope()\n"),
    ])
    .expect_err("unknown composable");
    assert!(
        messages(&unknown_composable).contains("unknown composable `auth.nope`"),
        "{:?}",
        unknown_composable
    );
}

#[test]
fn bad_arguments_are_static_errors() {
    for (entry, expected) in [
        ("run auth.login(1, 2)\n", "takes 1 positional"),
        ("run auth.login(name='x', extra=1)\n", "unexpected keyword"),
        ("run auth.login()\n", "missing required"),
        ("run auth.login(1)\n", "expects `str`"),
    ] {
        let result = compile(&[
            (
                "hydro.toml",
                "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n\n[types]\nmode = \"strict\"\n\n[app]\nentry = \"executors.main\"\n",
            ),
            (
                "composables/auth.py",
                "def login(name: str) -> str:\n    return name\n",
            ),
            ("executors/main.py", entry),
        ]);
        let diagnostics = result.err().unwrap_or_else(|| panic!("{entry} must fail"));
        assert!(
            messages(&diagnostics).contains(expected),
            "{entry}: expected {expected:?}, got {:?}",
            diagnostics
        );
    }
}

#[test]
fn run_name_is_file_local_and_repeatable() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "executors/main.py",
            "run first():\n    print('one')\n\nrun first():\n    print('two')\n\nx = 1\n",
        ),
    ]);
    result.expect("a run-local function may be declared and run repeatedly");
}

#[test]
fn importing_a_run_local_name_from_another_file_is_an_error() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "executors/helper.py",
            "run helper():\n    print('helper')\n",
        ),
        (
            "executors/main.py",
            "from executors.helper import helper\n\nhelper()\n",
        ),
    ]);
    let diagnostics = result.expect_err("file-local name imported");
    assert!(
        messages(&diagnostics).contains("file-local"),
        "{:?}",
        diagnostics
    );
}

#[test]
fn run_address_of_a_file_local_name_is_an_error() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "executors/helper.py",
            "run helper():\n    print('helper')\n",
        ),
        ("executors/main.py", "run executors.helper.helper()\n"),
    ]);
    let diagnostics = result.expect_err("unknown address");
    assert!(
        messages(&diagnostics).contains("unknown composable"),
        "{:?}",
        diagnostics
    );
    assert!(
        messages(&diagnostics).contains("file-local"),
        "the help must tell the user to write a composable: {:?}",
        diagnostics
    );
}

#[test]
fn decorators_are_global_without_import() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "composables/decorators/retry.py",
            "def retry(fn):\n    return fn\n",
        ),
        (
            "composables/auth.py",
            "@decorators.retry\ndef login():\n    return 1\n",
        ),
        ("executors/main.py", "run auth.login()\n"),
    ]);
    result.expect("a global decorator must resolve without an import");

    let unknown = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "composables/auth.py",
            "@decorators.nope\ndef login():\n    return 1\n",
        ),
        ("executors/main.py", "run auth.login()\n"),
    ])
    .expect_err("unknown decorator");
    assert!(
        messages(&unknown).contains("unknown decorator `decorators.nope`"),
        "{:?}",
        unknown
    );
}

#[test]
fn shorthand_address_works() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "composables/greeting.py",
            "def greeting(name: str) -> str:\n    return 'Hello, ' + name + '!'\n",
        ),
        ("executors/main.py", "print(run greeting('Hydro'))\n"),
    ]);
    result.expect("a file may be addressed by its path when it exports its own name");
}

#[test]
fn ambiguous_addresses_are_errors() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        ("composables/a.py", "def a():\n    return 1\n"),
        ("composables/a/__init__.py", "def a():\n    return 2\n"),
        ("executors/main.py", "run a()\n"),
    ]);
    let diagnostics = result.expect_err("ambiguous address");
    assert!(
        messages(&diagnostics).contains("ambiguous") || messages(&diagnostics).contains("clashes"),
        "{:?}",
        diagnostics
    );
}

#[test]
fn entry_point_is_read_from_hydro_toml() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("app.start")),
        (
            "composables/greeting.py",
            "def greeting():\n    return 'hi'\n",
        ),
        ("app/start.py", "print(run greeting())\n"),
    ]);
    result.expect("a custom [app] entry must be compiled");

    let missing = compile(&[
        ("hydro.toml", &hydro_toml("app.missing")),
        ("executors/main.py", "print(1)\n"),
    ])
    .expect_err("missing entry");
    assert!(
        messages(&missing).contains("application entry `app.missing` was not found"),
        "{:?}",
        missing
    );
}

#[test]
fn direct_execution_of_a_composable_is_an_error() {
    let root = temp_project(
        "direct",
        &[
            ("hydro.toml", &hydro_toml("executors.main")),
            (
                "composables/greeting.py",
                "def greeting():\n    return 'hi'\n",
            ),
            ("executors/main.py", "print(run greeting())\n"),
        ],
    );
    let diagnostics = check_file_resolved(&root.join("composables/greeting.py"))
        .expect_err("a composable is not an entry point");
    assert!(
        messages(&diagnostics).contains("cannot be executed directly"),
        "{:?}",
        diagnostics
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn explicit_import_of_a_composable_is_an_error() {
    let result = compile(&[
        ("hydro.toml", &hydro_toml("executors.main")),
        (
            "composables/greeting.py",
            "def greeting():\n    return 'hi'\n",
        ),
        (
            "executors/main.py",
            "from composables.greeting import greeting\n\nprint(greeting())\n",
        ),
    ]);
    let diagnostics = result.expect_err("explicit composable import");
    assert!(
        messages(&diagnostics).contains("must not be imported explicitly"),
        "{:?}",
        diagnostics
    );
}

#[test]
fn explicit_mode_finds_composables_without_a_hydro_toml() {
    let root = temp_project(
        "explicit",
        &[
            (
                "composables/greeting.py",
                "def greeting():\n    return 'hi'\n",
            ),
            ("executors/main.py", "print(run greeting())\n"),
        ],
    );
    let options = CompileOptions::default().with_semantics(SemanticsMode::HydroNative);
    check_file_with_options(&root.join("executors/main.py"), &options)
        .expect("explicit Hydro mode must discover the project root's composables");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn source_api_accepts_run_in_hydro_mode() {
    let options = CompileOptions::default().with_semantics(SemanticsMode::HydroNative);
    let program = hydro_frontend::check_source_with_options(
        "run startup():\n    print('x')\n",
        "virtual_hydro.py",
        &options,
    )
    .expect("the source API must parse the contextual keyword");
    assert!(program.functions.len() >= 2, "definition plus module body");
}

#[test]
fn default_mode_keeps_run_as_an_identifier() {
    let source = "run = 3\nprint(run)\n";
    let program = check_source(source, "default.py").expect("default mode");
    assert!(!program.functions.is_empty());

    let root = temp_project(
        "default-mode",
        &[
            ("hydro.toml", "[project]\nname = \"demo\"\n"),
            ("main.py", "run = 3\nprint(run)\n"),
        ],
    );
    let options = CompileOptions::default();
    assert_eq!(options.semantics, SemanticsMode::PythonCompatible);
    check_file_with_options(&root.join("main.py"), &options)
        .expect("an explicit default compile keeps `run` as an identifier");
    let _ = fs::remove_dir_all(root);
}
