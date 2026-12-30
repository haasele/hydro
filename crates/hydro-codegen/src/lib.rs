//! Hydro code generator: lowers `hydro_ir::Program` to Cranelift IR and runs it
//! either through the JIT (`tea infuse`) or as a native object file (`tea build`).
//!
//! Runtime symbols are resolved from `hydro_runtime::abi` for the JIT and by the
//! linker for AOT. The exact ABI is documented in `docs/ARCHITECTURE.md` §3.

// Calling a finalized Cranelift JIT entry point requires transmuting its raw code pointer.
#![allow(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use hydro_ir::{Program, SemanticsMode};

mod backend;
mod lower;
pub mod size_report;

/// Options controlling code generation.
///
/// The default (see [`CodegenOptions::default`]) preserves the historical
/// output exactly: no profiling calls are emitted and function bodies keep
/// their source order.
#[derive(Clone, Debug, Default)]
pub struct CodegenOptions {
    /// Emit a `hydro_profile_hit` call at the entry of every generated IR
    /// function (including the module body). Wrappers are not instrumented.
    pub collect_profile: bool,
    /// Function-name -> observed call count. Used to emit hot functions first.
    ///
    /// When non-empty, real function bodies are lowered in descending observed
    /// count order (ties keep the original function-id order). Symbol ids,
    /// wrappers and semantics are unchanged. Missing names count as zero.
    pub hot_functions: HashMap<String, u64>,
}

/// AOT-only code generation options layered on top of [`CodegenOptions`].
///
/// AOT-only switches live in this separate type so adding them does not break
/// existing struct-literal [`CodegenOptions`] callers (notably Tea).
#[derive(Clone, Debug, Default)]
pub struct AotOptions {
    /// Shared lowering options (profiling and hot-function order).
    pub codegen: CodegenOptions,
    /// Put each generated function into its own section so an AOT linker can
    /// drop unreferenced code with `-Wl,--gc-sections` (alongside `strip`).
    /// Defaults to `false`; the JIT ignores section placement.
    pub function_sections: bool,
    /// Names of functions the runtime graph says are cold (never executed or
    /// reachable only through error paths). Their bodies are compiled with
    /// Cranelift's size-oriented `speed_and_size` optimization instead of the
    /// normal `speed` tier. Empty by default (identical output to HS5).
    pub cold_functions: BTreeSet<String>,
}

impl AotOptions {
    /// Layers the default AOT settings over base codegen options.
    pub fn new(codegen: CodegenOptions) -> AotOptions {
        AotOptions {
            codegen,
            function_sections: false,
            cold_functions: BTreeSet::new(),
        }
    }

    /// Enables or disables per-function section placement.
    pub fn function_sections(mut self, enabled: bool) -> AotOptions {
        self.function_sections = enabled;
        self
    }

    /// Marks function names as cold so their bodies use the size-oriented
    /// Cranelift optimization tier.
    pub fn cold_functions<I, S>(mut self, names: I) -> AotOptions
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.cold_functions = names.into_iter().map(Into::into).collect();
        self
    }
}

impl From<CodegenOptions> for AotOptions {
    fn from(codegen: CodegenOptions) -> AotOptions {
        AotOptions::new(codegen)
    }
}

/// Internal codegen failure (never used for user program errors; those are
/// reported by the frontend or at runtime through the exception protocol).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenError {
    pub message: String,
}

impl CodegenError {
    pub fn new(message: impl Into<String>) -> CodegenError {
        CodegenError {
            message: message.into(),
        }
    }
}

impl fmt::Display for CodegenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodegenError {}

/// Compile and execute the program in-process via Cranelift's JIT.
/// Returns the process exit code (0 or 1).
pub fn run_jit(program: &Program) -> Result<i32, CodegenError> {
    run_jit_with_options(program, &CodegenOptions::default())
}

/// Compile and execute the program in-process with explicit codegen options.
///
/// Returns the process exit code (0 or 1).
pub fn run_jit_with_options(
    program: &Program,
    options: &CodegenOptions,
) -> Result<i32, CodegenError> {
    backend::jit::run(program, options)
}

/// Compile the program to a relocatable native object file (ELF on Linux).
/// The object exports `hydro_main` and `main`; the latter is the AOT entry point.
pub fn compile_object(program: &Program) -> Result<Vec<u8>, CodegenError> {
    compile_object_with_options(program, &CodegenOptions::default())
}

/// Compile the program to a relocatable native object file with explicit
/// codegen options.
pub fn compile_object_with_options(
    program: &Program,
    options: &CodegenOptions,
) -> Result<Vec<u8>, CodegenError> {
    compile_object_with_semantics(program, options, SemanticsMode::PythonCompatible)
}

/// Compile the program to a relocatable native object file for one semantics
/// mode.
///
/// The mode does not change generated code (the frontend has already applied
/// the project checks), but a Hydro-native object carries a `.hydro.aot`
/// metadata section so a stale artifact built for the other mode can be
/// rejected instead of silently reused.
pub fn compile_object_with_semantics(
    program: &Program,
    options: &CodegenOptions,
    semantics: SemanticsMode,
) -> Result<Vec<u8>, CodegenError> {
    backend::aot::compile(program, options, semantics, false)
}

/// Compile the program to a relocatable native object file with AOT-specific
/// options (for example per-function sections for `--gc-sections` linking).
pub fn compile_object_with_aot_options(
    program: &Program,
    options: &AotOptions,
    semantics: SemanticsMode,
) -> Result<Vec<u8>, CodegenError> {
    backend::aot::compile_with_cold(
        program,
        &options.codegen,
        semantics,
        options.function_sections,
        &options.cold_functions,
    )
}

/// Build a stable cache key for an AOT compilation.
///
/// The key covers the typed program, the codegen options and the semantics
/// mode. Tea (or any cache owner) folds this into its local cache key, so a
/// Python-compatible and a Hydro-native build of the same source never collide.
pub fn aot_cache_key(
    program: &Program,
    options: &CodegenOptions,
    semantics: SemanticsMode,
) -> String {
    aot_cache_key_parts(program, options, semantics, false)
}

/// Build a stable cache key for AOT compilation with AOT-specific options.
///
/// The key covers the typed program, all codegen options (including
/// `function_sections`) and the semantics mode. The historical default key
/// (function sections disabled) is unchanged.
pub fn aot_cache_key_with_aot_options(
    program: &Program,
    options: &AotOptions,
    semantics: SemanticsMode,
) -> String {
    aot_cache_key_parts_with_cold(
        program,
        &options.codegen,
        semantics,
        options.function_sections,
        &options.cold_functions,
    )
}

fn aot_cache_key_parts(
    program: &Program,
    options: &CodegenOptions,
    semantics: SemanticsMode,
    function_sections: bool,
) -> String {
    let cold = BTreeSet::new();
    aot_cache_key_parts_with_cold(program, options, semantics, function_sections, &cold)
}

fn aot_cache_key_parts_with_cold(
    program: &Program,
    options: &CodegenOptions,
    semantics: SemanticsMode,
    function_sections: bool,
    cold_functions: &BTreeSet<String>,
) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    b"hydro-aot-cache-v1".hash(&mut hasher);
    format!("{program:?}").hash(&mut hasher);
    options.collect_profile.hash(&mut hasher);
    // Keep the historical default key unchanged; enabling function sections
    // changes the emitted object layout and therefore the key.
    if function_sections {
        function_sections.hash(&mut hasher);
    }
    if !cold_functions.is_empty() {
        b"cold".hash(&mut hasher);
        for name in cold_functions {
            name.hash(&mut hasher);
        }
    }
    let mut hot: Vec<(&String, &u64)> = options.hot_functions.iter().collect();
    hot.sort();
    for (name, count) in hot {
        name.hash(&mut hasher);
        count.hash(&mut hasher);
    }
    semantics.name().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Marker that prefixes the `.hydro.aot` metadata payload.
pub const AOT_METADATA_MAGIC: &[u8] = b"HYDRO-AOT-METADATA-v1\0";

/// Stable diagnostic code for an AOT semantics mismatch.
pub const AOT_SEMANTICS_CODE: &str = "HYD0407";

/// Encodes the mode marker embedded in a Hydro-native AOT object.
pub fn aot_metadata(semantics: SemanticsMode) -> Vec<u8> {
    let mut bytes = AOT_METADATA_MAGIC.to_vec();
    bytes.extend_from_slice(semantics.name().as_bytes());
    bytes.push(0);
    bytes
}

/// Reads the semantics mode from an AOT object produced by this crate.
///
/// `None` means the object predates the marker, which is the default
/// (Python-compatible) mode.
pub fn aot_artifact_semantics(object: &[u8]) -> Option<SemanticsMode> {
    let start = object
        .windows(AOT_METADATA_MAGIC.len())
        .position(|window| window == AOT_METADATA_MAGIC)?
        + AOT_METADATA_MAGIC.len();
    let rest = &object[start..];
    let end = rest
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(rest.len());
    std::str::from_utf8(&rest[..end])
        .ok()
        .and_then(SemanticsMode::parse)
}

/// Rejects an AOT artifact built for a different semantics mode.
pub fn check_aot_semantics(
    object: &[u8],
    requested: SemanticsMode,
) -> Result<SemanticsMode, CodegenError> {
    let stored = aot_artifact_semantics(object).unwrap_or(SemanticsMode::PythonCompatible);
    if stored != requested {
        return Err(CodegenError::new(format!(
            "{AOT_SEMANTICS_CODE}: AOT artifact was built with semantics `{}` but the current compilation requested `{}`; rebuild the artifact",
            stored.name(),
            requested.name()
        )));
    }
    Ok(stored)
}

/// Compile and execute with an explicit semantics mode.
///
/// The mode is already applied by the frontend; the JIT itself is mode
/// agnostic. This entry point exists so the toolchain can pass one options
/// value through check, JIT and AOT without losing the mode.
pub fn run_jit_with_semantics(
    program: &Program,
    options: &CodegenOptions,
    _semantics: SemanticsMode,
) -> Result<i32, CodegenError> {
    run_jit_with_options(program, options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hydro_ir::{
        Callee, Const, Expr, ExprKind, Function, FunctionId, LocalInfo, Stmt, StmtKind, Type,
    };

    /// `<module>` calling `hot()` then `cold()`; each callee assigns a local
    /// so its body is non-trivial and emitted as a real function.
    fn sample_program() -> Program {
        fn callee(name: &str, value: i64) -> Function {
            Function {
                name: name.to_string(),
                params: Vec::new(),
                capture_count: 0,
                ret_ty: Type::None,
                locals: vec![LocalInfo {
                    name: "x".to_string(),
                    ty: Type::Int,
                }],
                body: vec![Stmt::new(
                    StmtKind::Assign {
                        target: 0,
                        value: Expr::new(ExprKind::Const(Const::Int(value)), Type::Int, 1),
                    },
                    1,
                )],
                is_async: false,
                is_generator: false,
            }
        }

        fn call(id: FunctionId) -> Stmt {
            Stmt::new(
                StmtKind::Expr(Expr::new(
                    ExprKind::Call {
                        callee: Callee::Function(id),
                        args: Vec::new(),
                    },
                    Type::None,
                    1,
                )),
                1,
            )
        }

        Program {
            source_name: "test.py".to_string(),
            functions: vec![
                Function {
                    name: "<module>".to_string(),
                    params: Vec::new(),
                    capture_count: 0,
                    ret_ty: Type::None,
                    locals: Vec::new(),
                    body: vec![call(1), call(2)],
                    is_async: false,
                    is_generator: false,
                },
                callee("hot", 1),
                callee("cold", 2),
            ],
            main: 0,
            initializers: Vec::new(),
        }
    }

    fn profiled_options() -> CodegenOptions {
        let mut hot_functions = HashMap::new();
        hot_functions.insert("hot".to_string(), 100);
        hot_functions.insert("cold".to_string(), 3);
        hot_functions.insert("<module>".to_string(), 1);
        CodegenOptions {
            collect_profile: true,
            hot_functions,
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[test]
    fn default_options_emit_no_profile_import() {
        let object = compile_object(&sample_program()).expect("default object");
        assert!(!object.is_empty());
        assert!(!contains(&object, b"hydro_profile_hit"));
    }

    #[test]
    fn profiled_object_instruments_functions_and_stays_valid() {
        let program = sample_program();
        let default = compile_object(&program).expect("default object");
        let profiled =
            compile_object_with_options(&program, &profiled_options()).expect("profiled object");
        assert!(!default.is_empty());
        assert!(!profiled.is_empty());
        assert!(contains(&profiled, b"hydro_profile_hit"));
        assert_ne!(default, profiled);
    }

    #[test]
    fn hot_function_map_changes_object_layout() {
        let program = sample_program();
        let mut hot_first = HashMap::new();
        hot_first.insert("hot".to_string(), 100);
        hot_first.insert("cold".to_string(), 1);
        let mut cold_first = HashMap::new();
        cold_first.insert("hot".to_string(), 1);
        cold_first.insert("cold".to_string(), 100);
        let a = compile_object_with_options(
            &program,
            &CodegenOptions {
                collect_profile: false,
                hot_functions: hot_first,
            },
        )
        .expect("hot-first object");
        let b = compile_object_with_options(
            &program,
            &CodegenOptions {
                collect_profile: false,
                hot_functions: cold_first,
            },
        )
        .expect("cold-first object");
        assert_ne!(a, b, "different hotness must change emitted body order");
    }

    #[test]
    fn function_sections_change_the_object_and_keep_semantics() {
        let program = sample_program();
        let default = compile_object(&program).expect("default object");
        let sections = compile_object_with_aot_options(
            &program,
            &AotOptions::default().function_sections(true),
            SemanticsMode::PythonCompatible,
        )
        .expect("function-section object");
        assert!(!sections.is_empty());
        assert_ne!(default, sections);
        let mut hot = HashMap::new();
        hot.insert("hot".to_string(), 1);
        let options = CodegenOptions {
            collect_profile: false,
            hot_functions: hot,
        };
        let key = |sections| {
            aot_cache_key_with_aot_options(
                &program,
                &AotOptions {
                    codegen: options.clone(),
                    function_sections: sections,
                    cold_functions: BTreeSet::new(),
                },
                SemanticsMode::HydroNative,
            )
        };
        assert_ne!(key(false), key(true));
        assert_eq!(
            key(false),
            aot_cache_key(&program, &options, SemanticsMode::HydroNative),
            "the default AOT key stays compatible"
        );

        let cold = compile_object_with_aot_options(
            &program,
            &AotOptions::default()
                .function_sections(true)
                .cold_functions(["cold"]),
            SemanticsMode::HydroNative,
        )
        .expect("cold object");
        assert!(!cold.is_empty());
        assert_ne!(sections, cold, "cold size tier must change the object");
        let cold_key = aot_cache_key_with_aot_options(
            &program,
            &AotOptions::default().cold_functions(["cold"]),
            SemanticsMode::HydroNative,
        );
        assert_ne!(
            cold_key,
            key(false),
            "cold functions belong in the cache key"
        );
    }

    #[test]
    fn semantics_mode_changes_the_aot_cache_key() {
        let program = sample_program();
        let options = CodegenOptions::default();
        let python = aot_cache_key(&program, &options, SemanticsMode::PythonCompatible);
        let hydro = aot_cache_key(&program, &options, SemanticsMode::HydroNative);
        assert_ne!(python, hydro);
        assert_eq!(
            python,
            aot_cache_key(&program, &options, SemanticsMode::PythonCompatible),
            "the key must be deterministic"
        );
    }

    #[test]
    fn hydro_native_objects_carry_and_enforce_the_mode() {
        let program = sample_program();
        let options = CodegenOptions::default();
        let python = compile_object_with_options(&program, &options).expect("python object");
        let hydro = compile_object_with_semantics(&program, &options, SemanticsMode::HydroNative)
            .expect("hydro object");
        assert_eq!(aot_artifact_semantics(&python), None);
        assert_eq!(
            aot_artifact_semantics(&hydro),
            Some(SemanticsMode::HydroNative)
        );
        assert_ne!(python, hydro);
        assert_eq!(
            check_aot_semantics(&python, SemanticsMode::PythonCompatible).expect("python artifact"),
            SemanticsMode::PythonCompatible
        );
        assert_eq!(
            check_aot_semantics(&hydro, SemanticsMode::HydroNative).expect("hydro artifact"),
            SemanticsMode::HydroNative
        );
        let error = check_aot_semantics(&python, SemanticsMode::HydroNative)
            .expect_err("python artifact in hydro mode");
        assert!(error.message.contains(AOT_SEMANTICS_CODE), "{error}");
        let error = check_aot_semantics(&hydro, SemanticsMode::PythonCompatible)
            .expect_err("hydro artifact in python mode");
        assert!(error.message.contains(AOT_SEMANTICS_CODE), "{error}");
    }

    #[test]
    fn default_object_bytes_are_unchanged_by_the_mode_api() {
        let program = sample_program();
        let default = compile_object(&program).expect("default object");
        let explicit = compile_object_with_semantics(
            &program,
            &CodegenOptions::default(),
            SemanticsMode::PythonCompatible,
        )
        .expect("explicit python object");
        assert_eq!(default, explicit);
    }

    #[test]
    fn hot_function_map_runs_with_unchanged_semantics() {
        let program = sample_program();
        let default = run_jit(&program).expect("default run");
        let profiled = run_jit_with_options(&program, &profiled_options()).expect("profiled run");
        assert_eq!(default, 0);
        assert_eq!(profiled, default);
    }

    /// Runs source through the frontend and the JIT; an `assert` inside the
    /// program must hold (a failure raises and yields exit code 1).
    fn run_source(source: &str) {
        let program = hydro_frontend::check_source(source, "jit_test.py").expect("frontend");
        let code = run_jit(&program).expect("jit");
        assert_eq!(code, 0, "the program raised: {source}");
    }

    #[test]
    fn dynamic_signature_non_literal_defaults_are_bound_at_call_time() {
        // A default that is not a literal (`y=a`) only exists when the function
        // value is created, so the generated wrapper cannot embed it. A plain
        // (non-keyword) indirect call must apply the value stored in the
        // attached signature instead of the wrapper's `None` fallback.
        run_source(
            "\
def keyword_only(a):
    def f(*, y=a):
        return y
    return f()

assert keyword_only(3) == 3

def positional(a):
    def f(*args, y=a):
        return y
    return f()

assert positional(4) == 4

def literal(*args, y=5):
    return y

g = literal
assert g() == 5
",
        );
    }
}
