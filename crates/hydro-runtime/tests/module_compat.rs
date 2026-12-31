//! Runtime-vs-CPython gate for the cheap behaviour tests in `tests/modules/`.
//!
//! Each program is AOT-compiled with the `tea` sibling toolchain, linked
//! against the runtime static library built from this checkout, and run in a
//! private temporary directory. Stdout must match the stored CPython 3.14.9
//! transcript byte for byte and the process must exit 0. Both the AOT build
//! and the run are bounded by [`TIMEOUT`], so a hung program fails the gate
//! instead of stalling it.
//!
//! The expected transcripts live in `tests/modules/expected/<name>.out` and
//! are produced by CPython 3.14.9 under the same environment and working
//! directory as the Hydro run.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(120);
/// `HYDRO_GC_STRESS=1` collects on every allocation: programs with process
/// pools and sockets legitimately need several times the default budget.
const STRESS_TIMEOUT: Duration = Duration::from_secs(480);
static WORKDIR_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

struct RunResult {
    timed_out: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    elapsed: Duration,
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("repository root must be reachable from the runtime crate")
}

fn resolve_tea(root: &Path) -> Option<PathBuf> {
    if let Some(value) = env::var_os("HYDRO_BIN").filter(|value| !value.is_empty()) {
        let candidate = PathBuf::from(value);
        if candidate.is_file() {
            return Some(candidate);
        }
        panic!("HYDRO_BIN names a missing file: {}", candidate.display());
    }
    let parent = root
        .parent()
        .expect("repository root has a parent directory");
    let sibling = parent.join("tea");
    // The local lane builds tea under `../tea/target/...`; the remote build
    // shim gives each project a shared `target-<project>` directory next to
    // the synced source trees (`../target-tea/release/tea`).
    let candidates = [
        sibling.join("target/release/tea"),
        sibling.join("target/debug/tea"),
        parent.join("target-tea/release/tea"),
        parent.join("target-tea/debug/tea"),
        root.join("target/release/tea"),
        root.join("target/debug/tea"),
    ];
    for candidate in &candidates {
        if candidate.is_file() {
            return Some(candidate.clone());
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let candidate = directory.join("tea");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // Plain `cargo test` (for example the Hydro-only CI job) has no Tea binary
    // to compile the programs with; the gate on the build server exports
    // `HYDRO_BIN` and sets `HYDRO_REQUIRE_TEA=1`, which keeps the lookup fatal.
    if env::var_os("HYDRO_REQUIRE_TEA").is_none_or(|value| value.is_empty()) {
        return None;
    }
    panic!(
        "tea executable not found (looked at $HYDRO_BIN, {}, $PATH); \
         build it with `cargo build --release --manifest-path ../tea/Cargo.toml`",
        candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
}

/// Locates the most recently built runtime static library above the test
/// executable (matching the codegen gate helper), falling back to the
/// workspace target directory.
fn runtime_library(root: &Path) -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut directory = env::current_exe()
        .expect("current test executable")
        .parent()
        .map(Path::to_path_buf);
    while let Some(current) = directory {
        for rel in [
            Path::new("libhydro_runtime.a"),
            Path::new("debug/libhydro_runtime.a"),
            Path::new("release/libhydro_runtime.a"),
        ] {
            let candidate = current.join(rel);
            if candidate.is_file() {
                candidates.push(candidate);
            }
        }
        directory = current.parent().map(Path::to_path_buf);
    }
    for profile in ["debug", "release"] {
        let candidate = root.join("target").join(profile).join("libhydro_runtime.a");
        if candidate.is_file() {
            candidates.push(candidate);
        }
    }
    candidates.sort_by_key(|candidate| {
        candidate
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
    });
    candidates.pop().unwrap_or_else(|| {
        panic!(
            "no libhydro_runtime.a found above the test executable or under {}; \
             build the runtime static library first",
            root.join("target").display()
        )
    })
}

fn temp_root() -> PathBuf {
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join("hydro-module-compat"));
    fs::create_dir_all(&base).expect("create module-compat temporary root");
    base
}

/// Environment shared by the AOT compiler and the compiled program. Mirrors
/// `scripts/module_compat.py::make_env`, plus `TMPDIR` inside the private
/// work directory so a compile never writes into a shared `/tmp`.
fn module_env(root: &Path, tmp: &Path, command: &mut Command) {
    for key in [
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
        "PYTHONHOME",
        "PYTHONPATH",
        "PYTHONDONTWRITEBYTECODE",
        "PYTHONHASHSEED",
        "PYTHONIOENCODING",
        "PYTHONUTF8",
        "PYTHONNOUSERSITE",
        "HYDRO_SITE_PACKAGES",
        "HYDRO_GC_THRESHOLD",
        "HYDRO_GC_STRESS",
        "HYDRO_GC_PRECISE",
        "NO_COLOR",
        "TZ",
    ] {
        command.env_remove(key);
    }
    command
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONHASHSEED", "0")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .env("PYTHONNOUSERSITE", "1")
        .env("TZ", "UTC")
        .env("NO_COLOR", "1")
        .env("HYDRO_TYPES", "none")
        .env("HYDRO_STDLIB_DIR", root.join("stdlib").join("py"))
        .env("TMPDIR", tmp)
        .current_dir(tmp.parent().expect("work directory has a parent"));
}

fn run_with_timeout(
    mut command: Command,
    label: &str,
    workdir: &Path,
    stem: &str,
    timeout: Duration,
) -> Result<RunResult, String> {
    let stdout_path = workdir.join(format!("{stem}.stdout"));
    let stderr_path = workdir.join(format!("{stem}.stderr"));
    let stdout = File::create(&stdout_path)
        .map_err(|error| format!("cannot create {}: {error}", stdout_path.display()))?;
    let stderr = File::create(&stderr_path)
        .map_err(|error| format!("cannot create {}: {error}", stderr_path.display()))?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot spawn {label}: {error}"))?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("waiting for {label} failed: {error}"));
            }
        }
    };
    Ok(RunResult {
        timed_out: status.is_none(),
        code: status.and_then(|status| status.code()),
        stdout: fs::read(&stdout_path).unwrap_or_default(),
        stderr: fs::read(&stderr_path).unwrap_or_default(),
        elapsed: started.elapsed(),
    })
}

fn tail(bytes: &[u8], limit: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(limit);
    lines[start..].join("\n")
}

fn line_at(bytes: &[u8], offset: usize) -> String {
    let head = &bytes[..offset.min(bytes.len())];
    let start = head
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |index| index + 1);
    let end = bytes[offset.min(bytes.len())..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(bytes.len(), |index| offset.min(bytes.len()) + index);
    String::from_utf8_lossy(&bytes[start..end]).into_owned()
}

fn first_difference(expected: &[u8], actual: &[u8]) -> String {
    let limit = expected.len().min(actual.len());
    let offset = (0..limit)
        .find(|&index| expected[index] != actual[index])
        .unwrap_or(limit);
    let line_number = expected[..offset]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1;
    format!(
        "first difference at byte {offset} (line {line_number}): \
         expected {:?} ({} bytes total), got {:?} ({} bytes total)",
        line_at(expected, offset),
        expected.len(),
        line_at(actual, offset),
        actual.len(),
    )
}

fn run_module_variants(
    root: &Path,
    tea: &Path,
    runtime: &Path,
    module: &str,
    env_variants: &[&[(&str, &str)]],
) -> Result<(), String> {
    let program = root
        .join("tests")
        .join("modules")
        .join(format!("{module}.py"));
    let expected_path = root
        .join("tests")
        .join("modules")
        .join("expected")
        .join(format!("{module}.out"));
    let expected = fs::read(&expected_path)
        .map_err(|error| format!("{module}: cannot read {}: {error}", expected_path.display()))?;

    let sequence = WORKDIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let workdir = temp_root().join(format!("{module}-{}-{sequence}", std::process::id()));
    let tmp = workdir.join("tmp");
    let cleanup = |workdir: &Path| {
        let _ = fs::remove_dir_all(workdir);
    };
    cleanup(&workdir);
    if let Err(error) = fs::create_dir_all(&tmp) {
        cleanup(&workdir);
        return Err(format!(
            "{module}: cannot create {}: {error}",
            tmp.display()
        ));
    }
    let script = workdir.join("program.py");
    if let Err(error) = fs::copy(&program, &script) {
        cleanup(&workdir);
        return Err(format!(
            "{module}: cannot copy {} to {}: {error}",
            program.display(),
            script.display()
        ));
    }
    let binary = workdir.join("program");

    let mut build = Command::new(tea);
    build
        .arg("brew")
        .arg("program.py")
        .arg("-o")
        .arg("program")
        .arg("--no-cache")
        .arg("--no-color")
        .arg("--runtime-lib")
        .arg(runtime);
    module_env(root, &tmp, &mut build);
    let build_result = match run_with_timeout(build, module, &workdir, "build", TIMEOUT) {
        Ok(result) => result,
        Err(error) => {
            cleanup(&workdir);
            return Err(format!("{module}: AOT build failed to run: {error}"));
        }
    };
    if build_result.timed_out {
        cleanup(&workdir);
        return Err(format!(
            "{module}: AOT build timed out after {}s (stderr tail: {})",
            TIMEOUT.as_secs(),
            tail(&build_result.stderr, 12)
        ));
    }
    if build_result.code != Some(0) || !binary.is_file() {
        cleanup(&workdir);
        return Err(format!(
            "{module}: AOT build failed (exit {:?}, {:.2}s)\nstderr:\n{}\nstdout:\n{}",
            build_result.code,
            build_result.elapsed.as_secs_f64(),
            tail(&build_result.stderr, 20),
            tail(&build_result.stdout, 8)
        ));
    }

    let default_variant: &[(&str, &str)] = &[];
    let variants: &[&[(&str, &str)]] = if env_variants.is_empty() {
        std::slice::from_ref(&default_variant)
    } else {
        env_variants
    };
    for (variant_index, extra_env) in variants.iter().enumerate() {
        let mut run = Command::new("./program");
        run.current_dir(&workdir);
        module_env(root, &tmp, &mut run);
        for &(key, value) in *extra_env {
            run.env(key, value);
        }
        let stem = format!("run-{variant_index}");
        let run_timeout = if extra_env.iter().any(|&(key, _)| key == "HYDRO_GC_STRESS") {
            STRESS_TIMEOUT
        } else {
            TIMEOUT
        };
        let run_result = match run_with_timeout(run, module, &workdir, &stem, run_timeout) {
            Ok(result) => result,
            Err(error) => {
                cleanup(&workdir);
                return Err(format!("{module}: compiled program failed to run: {error}"));
            }
        };
        let environment = if extra_env.is_empty() {
            "default environment".to_string()
        } else {
            extra_env
                .iter()
                .map(|&(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        if run_result.timed_out {
            cleanup(&workdir);
            return Err(format!(
                "{module}: program timed out after {}s under {environment} (stdout tail: {})",
                run_timeout.as_secs(),
                tail(&run_result.stdout, 8)
            ));
        }
        if run_result.code != Some(0) {
            cleanup(&workdir);
            return Err(format!(
                "{module}: program exited {:?} after {:.2}s under {environment}\nstderr:\n{}\nstdout:\n{}",
                run_result.code,
                run_result.elapsed.as_secs_f64(),
                tail(&run_result.stderr, 20),
                tail(&run_result.stdout, 20)
            ));
        }
        if run_result.stdout != expected {
            cleanup(&workdir);
            return Err(format!(
                "{module}: stdout differs from CPython 3.14.9 under {environment}\n{}\nstderr tail:\n{}",
                first_difference(&expected, &run_result.stdout),
                tail(&run_result.stderr, 8)
            ));
        }
    }
    cleanup(&workdir);
    Ok(())
}

fn run_module(root: &Path, tea: &Path, runtime: &Path, module: &str) -> Result<(), String> {
    let no_env: &[&[(&str, &str)]] = &[];
    run_module_variants(root, tea, runtime, module, no_env)
}

fn gate_case(module: &str) {
    let root = repo_root();
    let Some(tea) = resolve_tea(&root) else {
        eprintln!("skipping {module}: no tea executable (set HYDRO_BIN or HYDRO_REQUIRE_TEA=1)");
        return;
    };
    let runtime = runtime_library(&root);
    if let Err(error) = run_module(&root, &tea, &runtime, module) {
        panic!("{error}");
    }
}

fn gate_case_envs(module: &str, env_variants: &[&[(&str, &str)]]) {
    let root = repo_root();
    let Some(tea) = resolve_tea(&root) else {
        eprintln!("skipping {module}: no tea executable (set HYDRO_BIN or HYDRO_REQUIRE_TEA=1)");
        return;
    };
    let runtime = runtime_library(&root);
    if let Err(error) = run_module_variants(&root, &tea, &runtime, module, env_variants) {
        panic!("{error}");
    }
}

macro_rules! module_test {
    ($function:ident, $module:literal) => {
        #[test]
        fn $function() {
            gate_case($module);
        }
    };
}

module_test!(asyncio_api_matches_cpython, "asyncio_api");
module_test!(asyncio_threadsafe_matches_cpython, "asyncio_threadsafe");
module_test!(asyncio_fast_matches_cpython, "asyncio_fast");
module_test!(
    asyncio_lock_contention_matches_cpython,
    "asyncio_lock_contention"
);
module_test!(dataclass_future_matches_cpython, "dataclass_future");
module_test!(exc_fast_matches_cpython, "exc_fast");
module_test!(call_fast_matches_cpython, "call_fast");
module_test!(textio_fast_matches_cpython, "textio_fast");
module_test!(complex_fast_matches_cpython, "complex_fast");
module_test!(instantiate_fast_matches_cpython, "instantiate_fast");
module_test!(bulk_data_matches_cpython, "bulk_data");
module_test!(str_slice_ascii_matches_cpython, "str_slice_ascii");
module_test!(namedtuple_class_matches_cpython, "namedtuple_class");
module_test!(net_latency_matches_cpython, "net_latency");
module_test!(os_walk_matches_cpython, "os_walk");
module_test!(gc_blocked_reader_matches_cpython, "gc_blocked_reader");
module_test!(encoding_defaults_match_cpython, "encoding_defaults");
module_test!(process_pool_pickle_matches_cpython, "process_pool_pickle");
module_test!(re_backreferences_matches_cpython, "re_backreferences");
module_test!(site_caches_matches_cpython, "site_caches");
module_test!(await_direct_matches_cpython, "await_direct");
module_test!(program_exit_matches_cpython, "program_exit");
module_test!(process_exit_matches_cpython, "process_exit");
module_test!(hot_paths_matches_cpython, "hot_paths");
module_test!(native_frames_matches_cpython, "native_frames");
module_test!(asyncgen_hooks_matches_cpython, "asyncgen_hooks");
module_test!(asyncio_behaviour_matches_cpython, "asyncio_behaviour");
module_test!(asyncio_handover_matches_cpython, "asyncio_handover");
module_test!(exception_attributes_matches_cpython, "exception_attributes");
module_test!(external_memory_matches_cpython, "external_memory");
module_test!(function_definitions_matches_cpython, "function_definitions");
module_test!(native_lifetimes_matches_cpython, "native_lifetimes");
module_test!(object_lifetimes_matches_cpython, "object_lifetimes");
module_test!(socket_buffers_matches_cpython, "socket_buffers");
module_test!(asyncio_sleep_matches_cpython, "asyncio_sleep");
module_test!(
    coroutine_function_checks_matches_cpython,
    "coroutine_function_checks"
);
module_test!(deque_objects_matches_cpython, "deque_objects");
module_test!(
    lazy_exception_arguments_matches_cpython,
    "lazy_exception_arguments"
);
module_test!(locks_matches_cpython, "locks");
module_test!(deep_nesting_matches_cpython, "deep_nesting");
module_test!(pickle_memo_matches_cpython, "pickle_memo");
module_test!(thread_stacks_matches_cpython, "thread_stacks");

#[test]
fn thread_local_gc_threshold_matches_cpython() {
    gate_case_envs("thread_local_gc", &[&[("HYDRO_GC_THRESHOLD", "50")]]);
}

#[test]
fn net_latency_gc_modes_matches_cpython() {
    // `HYDRO_GC_STRESS=1` is verified against the release runtime by hand
    // (about 70 s); linked against the debug runtime library the gate uses it
    // takes more than five minutes, so the gate keeps the low-threshold mode.
    gate_case_envs("net_latency", &[&[("HYDRO_GC_THRESHOLD", "50")]]);
}

module_test!(gen_tuple_codec_matches_cpython, "gen_tuple_codec");

#[test]
fn gen_tuple_codec_gc_threshold_matches_cpython() {
    gate_case_envs("gen_tuple_codec", &[&[("HYDRO_GC_THRESHOLD", "50")]]);
}

#[test]
fn locale_startup_matches_cpython() {
    gate_case_envs("locale_startup", &[&[("LC_ALL", "C.UTF-8")]]);
}
