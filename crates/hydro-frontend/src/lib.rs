//! Hydro frontend: parse Python source, lower it to typed IR, infer/validate
//! types, and report source-located diagnostics.
//!
//! Public contract (used by the Tea toolchain and tests):
//! [`check_source`] returns either a fully typed [`Program`] or a non-empty list
//! [`Diagnostic`]s. [`check_file`] additionally resolves imports of user
//! modules and packages (siblings, site-packages, `PYTHONPATH` and the vendored
//! `stdlib/py` tree) and links them into one program. Both must
//! never panic on user input.
//!
//! [`session::SessionCompiler`] builds incremental REPL/interpreter fragments
//! on top of the same parser, lowerer and type checker, preserving modules,
//! import bindings and session globals between fragments.

pub mod composables;
pub mod config;
pub mod conventions;
pub mod diag;
pub mod graphs;
pub mod layers;
mod lower;
pub mod project;
pub mod provenance;
pub mod prune;
mod run_syntax;
mod sema;
pub mod session;
pub mod source_ext;
pub mod strict;

pub use composables::Registry;
pub use config::{parse_hydro_toml, ProjectConfig, Target, TargetMode};
pub use conventions::{
    apply_convention_suggestions, check_conventions, check_conventions_with_config,
    suggest_conventions, write_conventions, CategoryProfile, ConventionConfig, ConventionRule,
    ConventionsReport, Finding, KindProfile, NamingStyle, Outlier, Proposal, Severity, StyleCount,
};
pub use diag::Diagnostic;
pub use graphs::{execution_to_mermaid, read_execution, ExecutionEvent, LinkedEdge, LinkedGraph};
use hydro_ir::SemanticsMode;
pub use layers::{
    check_project, CheckedProject, DependencyGraph, GraphEdge, GraphNode, Role, ROOTS,
};
pub use project::{init_project, scaffold_files, ScaffoldFile};
pub use provenance::{annotate, ProvenanceCall};
pub use prune::{PrunedFunction, PrunedReport};
pub use session::{
    is_incomplete, SessionCompiler, SessionEntry, SessionFragment, SessionImport, SessionOptions,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
pub use strict::{
    analyze as analyze_strict, apply_suggestions, mode_pragma, suggest_annotations, CompileOptions,
    Suggestion, SuggestionKind, TypeMode,
};

use hydro_ir::{FunctionId, ParamKind, Program};
use rustpython_parser::{ast, Mode, TemplateString};

use diag::codes;
use lower::{HFunction, HParam, LHir, Lowerer, UserModule};
use sema::{Infer, Ty};

/// Parse, lower, type-check and return a fully typed program.
///
/// Errors are collected rather than short-circuited where practical; the
/// returned vector is never empty on failure.
pub fn check_source(source: &str, filename: &str) -> Result<Program, Vec<Diagnostic>> {
    let (module, templates) = parse_module(source, filename)?;

    let mut infer = Infer::new();
    let mut lowerer = Lowerer::new(source, filename, &mut infer);
    lowerer.set_templates(&templates);
    let hir = lowerer.lower_module(&module);
    let diags = std::mem::take(&mut lowerer.diags);
    drop(lowerer);
    if !diags.is_empty() {
        return Err(diags);
    }

    sema::check(&hir, &mut infer, filename)?;
    Ok(sema::emit(&hir, &mut infer))
}

/// Like [`check_source`], but with an explicit typing mode.
///
/// The strict layer (`docs/STRICT_TYPING.md`) runs first and reports `HYD03xx`
/// diagnostics for missing or wrong written annotations; the normal gradual
/// checker then runs exactly as before. A file-level `# hydro: types=...`
/// pragma overrides `options.types`. `check_source` itself stays gradual so the
/// compatibility tests and third-party sources keep CPython semantics.
pub fn check_source_with_options(
    source: &str,
    filename: &str,
    options: &CompileOptions,
) -> Result<Program, Vec<Diagnostic>> {
    let mode = mode_pragma(source).unwrap_or(options.types);
    if options.semantics.is_hydro() {
        return check_source_hydro(source, filename, mode, options.graph);
    }
    let mut strict_diagnostics = strict::analyze(source, filename, mode);
    let result = check_source(source, filename);
    match result {
        Ok(program) if strict_diagnostics.is_empty() => Ok(program),
        Ok(_) => {
            strict_diagnostics.sort_by_key(|a| (a.line, a.col));
            Err(strict_diagnostics)
        }
        Err(mut diagnostics) => {
            strict_diagnostics.append(&mut diagnostics);
            strict_diagnostics.sort_by_key(|a| (a.line, a.col));
            strict_diagnostics.dedup();
            Err(strict_diagnostics)
        }
    }
}

/// Hydro-native variant of [`check_source`]: parses `run` contextually and,
/// when the filename sits in a project, resolves composable addresses.
fn check_source_hydro(
    source: &str,
    filename: &str,
    mode: TypeMode,
    graph: bool,
) -> Result<Program, Vec<Diagnostic>> {
    let mut diagnostics = strict::analyze_hydro(source, filename, mode);
    let path = Path::new(filename);
    let root = config::discover(path)
        .ok()
        .flatten()
        .map(|discovered| discovered.root)
        .or_else(|| {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(|| PathBuf::from("."));
    let registry = Registry::discover(&root);
    let (mut module, templates, syntax) = run_syntax::parse_hydro_module(source, filename)?;
    let info = composables::prepare_module_with_graph(
        &mut module,
        source,
        filename,
        &syntax,
        &registry,
        mode,
        graph,
        false,
        &mut diagnostics,
    );
    if !diagnostics.is_empty() {
        diagnostics.sort_by_key(|a| (a.file.clone(), a.line, a.col));
        diagnostics.dedup();
        return Err(diagnostics);
    }

    let mut infer = Infer::new();
    let mut lowerer = Lowerer::new(source, filename, &mut infer);
    lowerer.set_templates(&templates);
    lowerer.set_run_calls(info.run_calls);
    let hir = lowerer.lower_module(&module);
    let diags = std::mem::take(&mut lowerer.diags);
    drop(lowerer);
    if !diags.is_empty() {
        return Err(diags);
    }
    sema::check(&hir, &mut infer, filename)?;
    Ok(sema::emit(&hir, &mut infer))
}

/// Like [`check_file`], but with an explicit typing mode for the entry unit.
///
/// Imported modules are always checked gradually (they are third-party or
/// stdlib code), matching the scope rule in `docs/STRICT_TYPING.md`. The entry
/// source's `# hydro: types=...` pragma overrides `options.types`.
pub fn check_file_with_options(
    path: &Path,
    options: &CompileOptions,
) -> Result<Program, Vec<Diagnostic>> {
    let display = path.to_string_lossy().into_owned();
    let entry = fs::read_to_string(path).unwrap_or_default();
    // Project discovery walks up the directory tree; a relative path such as
    // `executors/main.hy` (or a bare `main.hy`) must walk from its absolute
    // location, otherwise the project root comes out relative or empty.
    let absolute = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let discovered = config::discover(&absolute)?;
    let semantics = if options.semantics.is_hydro() {
        SemanticsMode::HydroNative
    } else {
        discovered
            .as_ref()
            .and_then(|found| found.config.semantics)
            .unwrap_or_default()
    };
    let project_root = discovered
        .as_ref()
        .map(|found| found.root.clone())
        .or_else(|| hydro_project_root(&absolute))
        .or_else(|| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut diagnostics = Vec::new();
    if semantics.is_hydro() {
        let checked = layers::check_project(&project_root);
        // The graph is part of the result, including when it contains the
        // violating edges. A write failure is not a source error.
        let _ = checked.graph.write(&project_root);
        diagnostics.extend(checked.diagnostics);
    }
    let mode = mode_pragma(&entry)
        .or_else(|| discovered.as_ref().and_then(|found| found.config.types))
        .unwrap_or(options.types);
    if semantics.is_hydro() {
        diagnostics.extend(strict::analyze_hydro(&entry, &display, mode));
    } else {
        diagnostics.extend(strict::analyze(&entry, &display, mode));
    }
    let result = if semantics.is_hydro() {
        if composables::is_composable_path(&project_root, path) {
            diagnostics.push(
                Diagnostic::new(
                    &display,
                    1,
                    1,
                    "a composable file cannot be executed directly",
                )
                .with_code(composables::COMPOSABLE)
                .with_help("run the application entry point; composables are called with `run`"),
            );
        }
        // Hydro projects import `composables`/`models` from the project root,
        // not only from the entry file's directory.
        let prune_enabled = options.prune
            && discovered
                .as_ref()
                .and_then(|found| found.config.prune)
                .unwrap_or(true);
        let hydro = HydroCompile {
            registry: composables::Registry::discover(&project_root),
            types: mode,
            graph: options.graph,
            prune: prune_enabled,
        };
        check_file_uncached_with_root(path, Some(&project_root), Some(hydro))
    } else {
        check_file(path)
    };
    match result {
        Ok(program) if diagnostics.is_empty() => Ok(program),
        Ok(_) => {
            diagnostics.sort_by_key(|a| (a.file.clone(), a.line, a.col));
            diagnostics.dedup();
            Err(diagnostics)
        }
        Err(mut errors) => {
            diagnostics.append(&mut errors);
            diagnostics.sort_by_key(|a| (a.file.clone(), a.line, a.col));
            diagnostics.dedup();
            Err(diagnostics)
        }
    }
}

/// Compiles `path` with the `hydro.toml` half of the semantics contract.
///
/// This is the Tea-side entry point for a command that does not pass
/// `--use-hydro-semantics`: the nearest `hydro.toml` activates Hydro semantics
/// only when it contains `semantics = "hydro"`. Pass a [`CompileOptions`] with
/// [`SemanticsMode::HydroNative`] to `check_file_with_options` for the explicit
/// flag path.
pub fn check_file_resolved(path: &Path) -> Result<Program, Vec<Diagnostic>> {
    let options = config::options_for_path(path)?;
    check_file_with_options(path, &options)
}

/// Compiles a whole Hydro application from its project root.
///
/// The `[app] entry` (default `executors.main`) is resolved below `root` and
/// compiled together with every module reachable through imports and `run`.
/// This is the frontend half of `tea build`/`tea brew`; it deliberately owns no
/// CLI or packaging logic.
pub fn compile_project(root: &Path) -> Result<Program, Vec<Diagnostic>> {
    compile_project_with_options(root, &CompileOptions::default())
}

/// Like [`compile_project`], with caller options such as the opt-in runtime
/// execution graph. Project configuration still wins for `semantics` and
/// `types`; the graph flag has no project-file spelling and is only set through
/// this parameter (Tea maps `--graph`/`--execution-graph` onto it).
pub fn compile_project_with_options(
    root: &Path,
    options: &CompileOptions,
) -> Result<Program, Vec<Diagnostic>> {
    let config_path = root.join(config::CONFIG_FILE);
    if !config_path.is_file() {
        return Err(vec![Diagnostic::new(
            &config_path.to_string_lossy(),
            1,
            1,
            "project root has no `hydro.toml`",
        )
        .with_code(config::config_codes::CONFIG)
        .with_help(
            "run `tea init --use-hydro-semantics` or pass the directory that contains `hydro.toml`",
        )]);
    }
    let discovered = config::discover(&config_path)?;
    let Some(discovered) = discovered else {
        return Err(vec![Diagnostic::new(
            &config_path.to_string_lossy(),
            1,
            1,
            "project root has no `hydro.toml`",
        )
        .with_code(config::config_codes::CONFIG)]);
    };
    let entry = discovered
        .config
        .app_entry
        .clone()
        .or_else(|| discovered.config.entry.clone())
        .unwrap_or_else(|| "executors.main".to_string());
    let mut compile_options = options.clone();
    if let Some(semantics) = discovered.config.semantics {
        compile_options.semantics = semantics;
    }
    if let Some(types) = discovered.config.types {
        compile_options.types = types;
    }
    if let Some(prune) = discovered.config.prune {
        compile_options.prune = compile_options.prune && prune;
    }

    let relative = entry.replace('.', "/");
    let candidates = [
        root.join(format!("{relative}.hy")),
        root.join(&relative).join("__init__.hy"),
        root.join(format!("{relative}.py")),
        root.join(&relative).join("__init__.py"),
    ];
    let Some(path) = candidates.iter().find(|candidate| candidate.is_file()) else {
        return Err(vec![Diagnostic::new(
            &config_path.to_string_lossy(),
            1,
            1,
            format!("application entry `{entry}` was not found"),
        )
        .with_code(config::config_codes::CONFIG)
        .with_help(
            "set `[app] entry` to an existing module such as `executors.main`",
        )]);
    };
    check_file_with_options(path, &compile_options)
}

/// Finds the project root for an explicit `--use-hydro-semantics` compile that
/// has no `hydro.toml`: the nearest ancestor with a `composables/` directory.
fn hydro_project_root(path: &Path) -> Option<PathBuf> {
    let mut current = path.parent();
    while let Some(directory) = current {
        if directory.join("composables").is_dir() || directory.join(config::CONFIG_FILE).is_file() {
            return Some(directory.to_path_buf());
        }
        current = directory.parent();
    }
    None
}

/// Whether the entry-unit compile-time checks are enabled for a project
/// compile. A compatibility harness opts out with `HYDRO_TYPES=none` (the
/// official CPython triage does), keeping exact runtime semantics.
fn strict_checks_enabled() -> bool {
    match std::env::var("HYDRO_TYPES") {
        Ok(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "none" | "off" | "0" | "gradual"
        ),
        Err(_) => true,
    }
}

/// Parse `source` into a module AST plus the PEP 750 template side table,
/// reporting syntax errors (including malformed template strings) as
/// diagnostics.
fn parse_module(
    source: &str,
    filename: &str,
) -> Result<(ast::ModModule, Vec<TemplateString>), Vec<Diagnostic>> {
    let parsed = match rustpython_parser::parse_module_with_templates(source, filename) {
        Ok(module) => module,
        Err(error) => {
            let offset = u32::from(error.offset) as usize;
            let (line, col, end_col) = diag::syntax_span(source, offset);
            return Err(vec![Diagnostic::new(
                filename,
                line,
                col,
                format!("invalid syntax: {}", error.error),
            )
            .with_code(codes::SYNTAX)
            .with_span(end_col)
            .with_help("check the Python syntax near this position")]);
        }
    };

    match parsed.module {
        ast::Mod::Module(module) => Ok((module, parsed.templates)),
        _ => Err(vec![Diagnostic::new(
            filename,
            1,
            1,
            "unsupported parser mode",
        )]),
    }
}

/// Parse, lower and type-check a file together with the user modules it
/// imports.
///
/// `import foo` / `from foo import f` are resolved as Python modules: first
/// next to the importing file, then through `HYDRO_SITE_PACKAGES`, the
/// `VIRTUAL_ENV`/`CONDA_PREFIX` site-packages directories and `PYTHONPATH`,
/// and finally the pure-Python standard library vendored in Hydro's own
/// `stdlib/py` tree. User and project roots therefore win over the standard
/// library. Both plain modules
/// (`foo.py`) and packages
/// (`foo/__init__.py`) are supported, including dotted names, submodules and
/// relative imports. A directory without `__init__.py` is a namespace-package
/// segment: it is importable and acts as a search root for its submodules, but
/// it has no module body and therefore no initializer. Every module is loaded
/// once per canonical path; missing files and incompatible
/// extensions are reported as diagnostics. Import cycles bind the edge that
/// reaches a module still being initialized late, through its runtime global
/// table, so each unit is compiled and initialized exactly once. Imports
/// nested inside functions and classes only run when that code does: they are
/// recorded, and a declaration-only module from a site-packages tree or the
/// vendored standard library is linked ahead of the program so its member is a
/// compile-time binding; any other nested import raises the runtime import
/// error instead of failing compilation. Imports inside module-level
/// control flow (`if`/`for`/`while`/`with`) run while the module initializes,
/// so a module found on the search path is linked like a top-level import
/// while an absent one stays deferred; a module-level `try` body links only
/// modules whose initializer cannot fail inside the handler. Imported module
/// bodies are compiled into the returned [`Program`] and run before the entry
/// module (see [`Program::initializers`]). A module that reads a partially
/// initialized ancestor package (NumPy's `_typing` helpers read `numpy.dtype`)
/// is initialized after that package body when the import chain has a
/// function-only edge that can be relaxed; direct submodule imports keep the
/// existing dependency order.
///
/// Packages that expose members through PEP 562 `__getattr__` and
/// `importlib.import_module` (pydantic's `_dynamic_imports`) are handled by a
/// bounded discovery policy, not by compiling at runtime: relative module-name
/// string literals carried by dispatch containers or call arguments of a
/// **top-level** package initializer are resolved against that package and
/// loaded like ordinary modules, so their initializers run before the program
/// (see `dynamic_import_candidates`). Nested package initializers and plain
/// modules keep their tables lazy, because CPython only reaches them after the
/// enclosing package graph initialized. Missing, absolute, native and
/// syntactically unrelated strings are ignored.
pub fn check_file(path: &Path) -> Result<Program, Vec<Diagnostic>> {
    // Harnesses that compile the same failing file from many short-lived
    // processes (the official CPython tests spawn one child per method) can
    // opt into replaying a previous failure instead of re-resolving the whole
    // import graph. The cache is opt-in and scoped to a directory the caller
    // owns, so normal compiles never read or write it.
    if let Some(diagnostics) = read_compile_diagnostics(path) {
        return Err(diagnostics);
    }
    let result = check_file_uncached(path);
    if let Err(diagnostics) = &result {
        write_compile_diagnostics(path, diagnostics);
    }
    result
}

fn check_file_uncached(path: &Path) -> Result<Program, Vec<Diagnostic>> {
    check_file_uncached_with_root(path, None, None)
}

/// The Hydro-native half of a project compile: the statically discovered
/// composables and the typing mode used for run-call checks.
#[derive(Clone)]
struct HydroCompile {
    registry: composables::Registry,
    types: TypeMode,
    /// Opt-in runtime execution graph (HS3).
    graph: bool,
    /// Graph-based dead-code pruning (HS5), after `[build] prune` and
    /// `CompileOptions::prune`.
    prune: bool,
}

/// Parsed, `run`-prepared module plus its template side table.
type PreparedModule = (
    ast::ModModule,
    Vec<TemplateString>,
    composables::HydroModule,
);

/// Like [`check_file_uncached`], with an optional project root added to the
/// module search path.
///
/// Hydro-native projects pass the directory containing `hydro.toml`, so
/// `from composables.greeting import greeting` (and `models`/`connectors`) is
/// importable from `executors/`. The default mode passes `None` and keeps the
/// historical entry-directory search exactly.
fn check_file_uncached_with_root(
    path: &Path,
    module_root: Option<&Path>,
    hydro: Option<HydroCompile>,
) -> Result<Program, Vec<Diagnostic>> {
    let mut loader = ModuleLoader {
        hydro,
        ..ModuleLoader::default()
    };
    let display = path.to_path_buf();
    let key = fs::canonicalize(path).unwrap_or_else(|_| display.clone());
    let root = module_root
        .map(Path::to_path_buf)
        .or_else(|| {
            display
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(|| Path::new(".").to_path_buf());
    let entry = loader.load_file(
        key,
        display,
        "__main__".to_string(),
        String::new(),
        root.clone(),
    );
    if entry.is_some() && loader.diags.is_empty() {
        // Nested imports are deferred while the importing module is still
        // being scanned. Once every dependency is initialized, a
        // declaration-only site-packages or vendored standard-library module
        // can be linked eagerly and its member becomes a normal import target
        // at runtime.
        loader.preload_deferred_modules(&root);
        // A compiled extension imports Python modules from its own
        // package while it initializes; link those support modules and put
        // them before the unit that loads the extension.
        loader.preload_extension_support_modules(&root);
        // Honour the dependency edges added after the scan (extension
        // support and deferred preloads) in the initializer order. The
        // preload passes keep the entry unit last, so its index is the
        // last unit — the index `load_file` returned may have moved.
        if loader.diags.is_empty() {
            let entry = loader.units.len() - 1;
            loader.sort_units_by_dependencies(entry);
        }
    }

    if !loader.diags.is_empty() {
        return Err(loader.diags);
    }
    if loader.units.is_empty() {
        // Defensive: `load_file` reports diagnostics for every failure path.
        return Err(vec![Diagnostic::new(
            &path.to_string_lossy(),
            1,
            1,
            "cannot read module",
        )]);
    }

    let run_local = check_run_local_imports(&loader.units, &loader.by_name);
    if !run_local.is_empty() {
        return Err(run_local);
    }

    // Static provenance is a product of a Hydro-native compile, exactly like
    // the dependency graph: resolve every `run` origin through the registry
    // and publish `.hydro/graphs/provenance.json`. The original sources stay
    // untouched; the annotated view is rendered on demand.
    if let Some(hydro) = &loader.hydro {
        let calls: Vec<crate::provenance::ProvenanceCall> = loader
            .units
            .iter()
            .flat_map(|unit| unit.provenance.iter().cloned())
            .collect();
        let _ = crate::provenance::write(hydro.registry.root(), &calls);
    }

    let prune_request = loader
        .hydro
        .as_ref()
        .filter(|hydro| hydro.prune)
        .map(|hydro| prune::PruneRequest {
            root: hydro.registry.root(),
            registry: &hydro.registry,
        });
    lower_modules(
        &loader.units,
        &loader.namespaces,
        compat_runtime_errors(),
        prune_request,
    )
}

/// Rejects importing a `run name():` function from another file. Such a name is
/// file-local by contract and never becomes a composable address.
fn check_run_local_imports(
    units: &[LoadedModule],
    by_name: &HashMap<String, usize>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for unit in units {
        for import in composables::from_imports(&unit.module) {
            let Some(module) = imported_module_name(unit, &import) else {
                continue;
            };
            let Some(&target) = by_name.get(&module) else {
                continue;
            };
            let names = &units[target].run_def_names;
            for (name, span) in &import.names {
                if names.iter().any(|local| local == name) {
                    diagnostics.push(composables::file_local_error(
                        &unit.source,
                        &unit.display,
                        *span,
                    ));
                }
            }
        }
    }
    diagnostics
}

fn imported_module_name(unit: &LoadedModule, import: &composables::FromImport) -> Option<String> {
    if import.level == 0 {
        return import.module.clone();
    }
    let base = if unit.package.is_empty() {
        unit.name
            .rsplit_once('.')
            .map(|(package, _)| package.to_string())
            .unwrap_or_default()
    } else {
        unit.package.clone()
    };
    let mut parts: Vec<&str> = base.split('.').filter(|part| !part.is_empty()).collect();
    for _ in 1..import.level {
        parts.pop();
    }
    let mut full = parts.join(".");
    if let Some(module) = &import.module {
        if !full.is_empty() {
            full.push('.');
        }
        full.push_str(module);
    }
    (!full.is_empty()).then_some(full)
}

/// Directory for the opt-in compile-diagnostics cache.
const COMPILE_CACHE_ENV: &str = "HYDRO_COMPILE_CACHE_DIR";
const COMPILE_CACHE_MAGIC: &[u8] = b"HYDC1";

/// Return the cache slot for `path`, or `None` when the cache is not enabled
/// or the entry source cannot be read.
///
/// The key covers everything that changes the loaded module graph: the
/// canonical entry path, its source bytes, the process working directory and
/// the import-search and compatibility environment. A caller that owns a
/// per-run directory (the official triage harness) therefore gets reuse only
/// for identical compilations in that run.
fn compile_cache_slot(path: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};

    let dir = std::env::var_os(COMPILE_CACHE_ENV)?;
    if dir.is_empty() {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    let source = fs::read(&canonical).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    canonical.hash(&mut hasher);
    source.hash(&mut hasher);
    for name in [
        "PYTHONPATH",
        "HYDRO_STDLIB_DIR",
        "HYDRO_SITE_PACKAGES",
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
        "HYDRO_COMPAT_RUNTIME_ERRORS",
        "HYDRO_PYTEST",
    ] {
        name.hash(&mut hasher);
        std::env::var_os(name).hash(&mut hasher);
    }
    if let Ok(cwd) = std::env::current_dir() {
        cwd.hash(&mut hasher);
    }
    Some(Path::new(&dir).join(format!("{:016x}.diag", hasher.finish())))
}

/// Replay diagnostics cached for this exact compilation, if any.
fn read_compile_diagnostics(path: &Path) -> Option<Vec<Diagnostic>> {
    let slot = compile_cache_slot(path)?;
    let bytes = fs::read(slot).ok()?;
    decode_diagnostics(&bytes)
}

/// Record a failed compilation so identical later compilations can replay it.
fn write_compile_diagnostics(path: &Path, diagnostics: &[Diagnostic]) {
    if diagnostics.is_empty() {
        return;
    }
    let Some(slot) = compile_cache_slot(path) else {
        return;
    };
    let Some(parent) = slot.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let bytes = encode_diagnostics(diagnostics);
    // Write-then-rename keeps concurrent children from observing a partial
    // record; a lost race just compiles again.
    let temp = slot.with_extension(format!("tmp{}", std::process::id()));
    if fs::write(&temp, bytes).is_ok() && fs::rename(&temp, &slot).is_err() {
        let _ = fs::remove_file(&temp);
    }
}

fn encode_diagnostics(diagnostics: &[Diagnostic]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(COMPILE_CACHE_MAGIC);
    push_u32(&mut out, diagnostics.len() as u32);
    for diagnostic in diagnostics {
        push_str(&mut out, diagnostic.code);
        push_str(&mut out, &diagnostic.file);
        push_u32(&mut out, diagnostic.line);
        push_u32(&mut out, diagnostic.col);
        push_u32(&mut out, diagnostic.end_col);
        push_str(&mut out, &diagnostic.message);
        match &diagnostic.help {
            Some(help) => {
                out.push(1);
                push_str(&mut out, help);
            }
            None => out.push(0),
        }
    }
    out
}

fn decode_diagnostics(bytes: &[u8]) -> Option<Vec<Diagnostic>> {
    let mut cursor = CacheCursor { bytes, at: 0 };
    if cursor.take(COMPILE_CACHE_MAGIC.len())? != COMPILE_CACHE_MAGIC {
        return None;
    }
    let count = cursor.u32()?;
    let mut diagnostics = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let code = diagnostic_code(&cursor.string()?)?;
        let file = cursor.string()?;
        let line = cursor.u32()?;
        let col = cursor.u32()?;
        let end_col = cursor.u32()?;
        let message = cursor.string()?;
        let help = match cursor.byte()? {
            0 => None,
            1 => Some(cursor.string()?),
            _ => return None,
        };
        diagnostics.push(Diagnostic {
            code,
            file,
            line,
            col,
            end_col,
            message,
            help,
        });
    }
    if cursor.at != bytes.len() {
        return None;
    }
    Some(diagnostics)
}

/// Map a cached code back to the stable constants. Unknown codes cannot be
/// produced by this frontend; treat a corrupt record as a cache miss.
fn diagnostic_code(code: &str) -> Option<&'static str> {
    Some(match code {
        codes::SYNTAX => codes::SYNTAX,
        codes::UNSUPPORTED => codes::UNSUPPORTED,
        codes::GENERIC => codes::GENERIC,
        codes::NAME => codes::NAME,
        codes::TYPE => codes::TYPE,
        codes::CALL => codes::CALL,
        codes::CONTROL => codes::CONTROL,
        codes::ATTRIBUTE => codes::ATTRIBUTE,
        codes::INDEX => codes::INDEX,
        codes::DECL => codes::DECL,
        _ => return None,
    })
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_str(out: &mut Vec<u8>, value: &str) {
    push_u32(out, value.len() as u32);
    out.extend_from_slice(value.as_bytes());
}

struct CacheCursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl CacheCursor<'_> {
    fn take(&mut self, len: usize) -> Option<&[u8]> {
        let end = self.at.checked_add(len)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(*self.take(1)?.first()?)
    }

    fn u32(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).ok()
    }
}

/// Whether statically-invalid operations compile to runtime failures.
///
/// A Python program may contain expressions whose operand types are statically
/// known to be wrong (`None in 'abc'`, `'a' < 1`, an out-of-range builtin
/// arity). CPython compiles them and raises the corresponding exception when
/// the expression runs; the official test suite asserts exactly that runtime
/// behaviour. `tea check` keeps reporting these diagnostics, while the
/// compatibility suite runner sets `HYDRO_COMPAT_RUNTIME_ERRORS=1` so
/// compilation lowers them to the same dynamic operation the runtime already
/// implements. Syntax errors, unsupported constructs and import failures stay
/// fatal in both modes.
fn compat_runtime_errors() -> bool {
    std::env::var_os("HYDRO_COMPAT_RUNTIME_ERRORS")
        .is_some_and(|value| value != "0" && !value.is_empty())
}

/// Parse, lower and type-check a pytest test file together with every
/// ancestor `conftest.py`.
///
/// `conftest.py` units are loaded before the test file and linked as its
/// dependencies (root-most first, so the nearest conftest wins fixture
/// lookups). Their module bodies run once per child, before the test body, and
/// their fixtures are visible to the generated test wrappers by name. Returns
/// the same typed [`Program`] as [`check_file`].
pub fn check_pytest_file(path: &Path) -> Result<Program, Vec<Diagnostic>> {
    let mut loader = ModuleLoader::default();
    let display = path.to_path_buf();
    let key = fs::canonicalize(path).unwrap_or_else(|_| display.clone());
    let root = display
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    // Root-most conftest first. A deeper conftest depends on its parent so the
    // lowerer can reference parent fixtures while generating wrappers.
    let mut directories: Vec<PathBuf> = display
        .parent()
        .map(Path::ancestors)
        .into_iter()
        .flatten()
        .map(Path::to_path_buf)
        .collect();
    directories.reverse();
    directories.dedup();

    let mut conftests: Vec<usize> = Vec::new();
    for (index, directory) in directories.iter().enumerate() {
        let candidate = directory.join("conftest.py");
        if !candidate.is_file() {
            continue;
        }
        let conftest_key = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        let name = format!("conftest{index}");
        if let Some(unit) =
            loader.load_file(conftest_key, candidate, name, String::new(), root.clone())
        {
            if let Some(parent) = conftests.last().copied() {
                loader.units[unit].deps.push(parent);
            }
            conftests.push(unit);
        }
    }

    let entry = loader.load_file(
        key,
        display,
        "__main__".to_string(),
        String::new(),
        root.clone(),
    );
    if let Some(entry) = entry {
        for conftest in &conftests {
            if !loader.units[entry].deps.contains(conftest) {
                loader.units[entry].deps.push(*conftest);
            }
        }
        if loader.diags.is_empty() {
            loader.preload_deferred_modules(&root);
            loader.preload_extension_support_modules(&root);
            if loader.diags.is_empty() {
                // The preload passes keep the entry unit last, so its index
                // is the last unit even after they insert modules.
                let entry = loader.units.len() - 1;
                loader.sort_units_by_dependencies(entry);
            }
        }
    }

    if !loader.diags.is_empty() {
        return Err(loader.diags);
    }
    if loader.units.is_empty() {
        return Err(vec![Diagnostic::new(
            &path.to_string_lossy(),
            1,
            1,
            "cannot read module",
        )]);
    }
    lower_modules(
        &loader.units,
        &loader.namespaces,
        compat_runtime_errors(),
        None,
    )
}

/// A parsed module in dependency order (dependencies before importers).
pub(crate) struct LoadedModule {
    /// Full dotted module name; `__main__` for the entry file.
    name: String,
    /// `__package__`: the package relative imports resolve against.
    package: String,
    /// Display path used for diagnostics and tracebacks.
    display: String,
    source: String,
    module: ast::ModModule,
    /// PEP 750 template strings of this module, keyed by source range. The
    /// AST represents each literal as a reserved placeholder `Name`; the
    /// lowerer resolves it here and never treats it as a variable.
    templates: Vec<TemplateString>,
    /// Units this module imports, in discovery order.
    deps: Vec<usize>,
    /// Dependencies linked only because a nested import names them (see
    /// [`ModuleLoader::preload_deferred_modules`]). The importer's body
    /// does not execute those imports, so the ordering pass may relax the edge
    /// to break an initializer cycle; a module-level import of the same unit is
    /// never recorded here.
    deferred_deps: Vec<usize>,
    /// User modules this unit imports but cannot link directly: they are still
    /// initializing when the unit is loaded (an ancestor package, or a module
    /// that is importing this unit back). The lowerer binds their members late,
    /// through the runtime global table, and binds the module itself — not a
    /// package attribute — for `from . import sub`. A late module has no
    /// dependency edge, so its initializer normally runs after this unit: its
    /// members are readable only once the importing module's functions run.
    /// The exception is a late ancestor package that this unit does not depend
    /// on directly: `unit_initializer_order` runs the package body first so a
    /// helper can read the names it published before importing the helper.
    late: Vec<String>,
    /// Imports nested in functions, classes or compound bodies, recorded by
    /// the scan as `(module, member)` pairs. [`ModuleLoader`] preloads the
    /// declaration-only modules from a site tree or the vendored standard
    /// library and replaces their records with dependency edges; a record that
    /// survives binds a runtime import stub instead.
    deferred: Vec<(String, Option<String>)>,
    /// Module-level `from <module> import <member>` bindings inside a
    /// control-flow branch that may not run (`if`/loop/`with`/`try` handler).
    /// The member is bound only if that branch executes, so a member the
    /// linked module does not export stays a runtime `ImportError` instead of
    /// a compile-time rejection.
    conditional_members: Vec<(String, String)>,
    /// Module-level `from X import *` targets of this unit (see
    /// [`ImportScan::star_imports`]).
    star_imports: Vec<String>,
    /// Compiled extensions this unit imports, as `(import name, shared
    /// object path)`. A C extension's initializer may import Python modules
    /// that no source statement names (`numpy._core._exceptions`), so the
    /// loader links the declaration-only siblings of each referenced
    /// extension (see [`ModuleLoader::preload_extension_support_modules`]).
    extensions: Vec<(String, String)>,
    /// Hydro-native `run` expression offsets mapped to the generated import
    /// alias. Empty in the default mode.
    run_calls: HashMap<usize, String>,
    /// Names declared by `run name():` in this unit, which are file-local.
    run_def_names: Vec<String>,
    /// Start offsets of those definitions, so a repeated name is a legal
    /// redefinition rather than a static-linkage collision.
    run_def_offsets: HashSet<usize>,
    /// Statically resolved provenance of every `run` call in this unit (HS3).
    provenance: Vec<crate::provenance::ProvenanceCall>,
}

/// One module's import scan: linked dependencies, failure state and the
/// modules whose members must be bound late.
#[derive(Default)]
struct ImportScan {
    /// Units this module imports, in discovery order.
    deps: Vec<usize>,
    /// A diagnostic was produced for this subtree.
    failed: bool,
    /// Importable modules that must not become dependency edges.
    late: Vec<String>,
    /// Imports nested in functions, classes or compound bodies: the module
    /// (`from x import a` / `import x`) and the imported member, if any.
    /// They are never loaded; the lowerer binds the names to a runtime error
    /// stub (`dynamic import ... is not supported`).
    deferred: Vec<(String, Option<String>)>,
    /// Module-level `from <module> import <member>` bindings inside a branch
    /// that may not execute (see [`LoadedModule::conditional_members`]).
    conditional_members: Vec<(String, String)>,
    /// User modules this unit star-imports at module level (`from X import *`).
    /// Their literal `__all__` feeds the unit's effective `__all__`, mirroring
    /// the runtime `extend_all(module)` pattern NumPy uses to re-export whole
    /// dependency surfaces.
    star_imports: Vec<String>,
    /// Compiled extensions imported at module level, as `(import name, shared
    /// object path)`.
    extensions: Vec<(String, String)>,
    /// Dependencies linked from an import nested in a function or class body.
    /// Their statement runs only when that code does, so the initializer may
    /// stay after the importer even when the target reads the importer's
    /// namespace at module level (see `unit_initializer_order`).
    deferred_deps: Vec<usize>,
    /// The unit is a command-line script that dispatches on `sys.argv`
    /// (`Lib/test/audit-tests.py`): its function-local imports are branch
    /// bodies that a given run never reaches, so keep them deferred instead of
    /// compiling every branch's dependency tree.
    lazy_nested: bool,
}

impl ImportScan {
    /// Records a module whose members the lowerer resolves through the runtime
    /// global table instead of a direct link, or — for a submodule named by
    /// `from pkg import name` — the module value itself from the registry.
    fn record_late(&mut self, name: &str) {
        if !self.late.iter().any(|existing| existing == name) {
            self.late.push(name.to_string());
        }
    }

    /// Records an import that runs only when its enclosing code executes.
    fn record_deferred(&mut self, module: &str, member: Option<&str>) {
        let edge = (module.to_string(), member.map(str::to_string));
        if !self.deferred.contains(&edge) {
            self.deferred.push(edge);
        }
    }

    /// Records a module-level member binding inside a branch that may not run.
    fn record_conditional_member(&mut self, module: &str, member: &str) {
        let edge = (module.to_string(), member.to_string());
        if !self.conditional_members.contains(&edge) {
            self.conditional_members.push(edge);
        }
    }

    /// Records a compiled extension imported by this unit.
    fn record_extension(&mut self, module: &str, path: &str) {
        let edge = (module.to_string(), path.to_string());
        if !self.extensions.contains(&edge) {
            self.extensions.push(edge);
        }
    }
}

/// One module file found by the search path.
struct ResolvedModule {
    /// Module file, or the package directory for a namespace package.
    path: PathBuf,
    /// Full dotted module name.
    name: String,
    /// `__package__` of the module.
    package: String,
    /// Search root the module chain was found in.
    root: PathBuf,
    /// The segment is a namespace package: a directory without an
    /// `__init__.py`. It has no unit and no initializer; it only contributes
    /// its directory as a search root for submodules.
    namespace: bool,
}

/// Outcome of resolving and loading one dotted module name.
enum NamedLoad {
    /// Every loaded unit in the chain (package ancestors first, module last).
    /// Empty when the name resolves to a namespace package: it exists, but it
    /// has no body to initialize.
    Loaded(Vec<usize>),
    Missing,
    /// A diagnostic was already produced for the module (read/parse error).
    Failed,
    /// The module is already initializing (it is on the load stack, either the
    /// importer's ancestor package or a module reached through an import
    /// cycle): importable, but it must not become a dependency edge. Its
    /// members are bound late through the runtime global table, and its body
    /// still becomes exactly one initializer.
    InProgress,
}

#[derive(Default)]
struct ModuleLoader {
    /// Finalized modules in post-order (dependencies first, entry last).
    units: Vec<LoadedModule>,
    /// Canonical path -> unit index, so a file is loaded at most once.
    loaded: HashMap<PathBuf, usize>,
    /// Full dotted name -> unit index, so a module keeps one identity.
    by_name: HashMap<String, usize>,
    /// Canonical paths whose load failed; avoids duplicate diagnostics.
    failed: HashSet<PathBuf>,
    /// Modules currently being loaded, for cycle detection. Each frame holds
    /// the canonical path and the dotted name. Only module-level imports are
    /// linked, so every cycle this detects is a real cycle.
    stack: Vec<(PathBuf, String)>,
    /// Namespace packages (directories without `__init__.py`) the search path
    /// resolved while loading this program, in discovery order. They have no
    /// unit; the lowerer exposes them as empty user modules so `import pkg`
    /// and `from pkg import sub` bind like CPython.
    namespaces: Vec<String>,
    /// Hydro-native project context; `None` keeps the default parser and every
    /// historical behaviour exactly.
    hydro: Option<HydroCompile>,
    diags: Vec<Diagnostic>,
}

impl ModuleLoader {
    /// Parses one module with the mode-appropriate parser and, in Hydro mode,
    /// resolves `run`/decorator references and injects the ordinary imports.
    fn parse_and_prepare(
        &self,
        source: &str,
        filename: &str,
        display: &Path,
    ) -> Result<PreparedModule, Vec<Diagnostic>> {
        // Hydro-semantics rules govern the project's own files; the vendored
        // CPython standard library is plain Python and is compiled as such.
        let Some(hydro) = self
            .hydro
            .as_ref()
            .filter(|_| !is_bundled_stdlib_path(display))
        else {
            let (module, templates) = parse_module(source, filename)?;
            return Ok((module, templates, composables::HydroModule::default()));
        };
        let (mut module, templates, syntax) = run_syntax::parse_hydro_module(source, filename)?;
        let mut diagnostics = Vec::new();
        let info = composables::prepare_module_with_graph(
            &mut module,
            source,
            filename,
            &syntax,
            &hydro.registry,
            hydro.types,
            hydro.graph,
            composables::is_composable_path(hydro.registry.root(), display),
            &mut diagnostics,
        );
        if diagnostics.is_empty() {
            Ok((module, templates, info))
        } else {
            Err(diagnostics)
        }
    }

    /// Loads one source unit that has no file on disk (a REPL fragment,
    /// `<stdin>` or `<tea -c>`) and resolves its module-level imports.
    ///
    /// `virtual_key` is the loader identity of this unit: callers compiling
    /// several fragments must pass a fresh key per fragment so the units stay
    /// distinct. `filename` is the display name used for diagnostics and for
    /// resolving imports: a real path anchors the search at its directory,
    /// while `<stdin>` searches the current directory.
    ///
    /// Diagnostics produced while scanning imports are returned instead of
    /// being left in the loader, so a failed fragment can be rolled back by
    /// the caller.
    #[allow(dead_code)] // Public-to-the-crate session helper; `load_source_at` is used directly.
    pub(crate) fn load_source(
        &mut self,
        virtual_key: PathBuf,
        source: String,
        filename: String,
    ) -> Result<usize, Vec<Diagnostic>> {
        let importer_dir = Path::new(&filename)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        self.load_source_at(virtual_key, source, filename, importer_dir)
    }

    /// [`Self::load_source`] with an explicit import search root.
    pub(crate) fn load_source_at(
        &mut self,
        virtual_key: PathBuf,
        source: String,
        filename: String,
        importer_dir: PathBuf,
    ) -> Result<usize, Vec<Diagnostic>> {
        let diags_before = self.diags.len();
        let file = filename.clone();
        let display = PathBuf::from(&filename);
        let (module, templates, hydro) = self.parse_and_prepare(&source, &file, &display)?;

        self.stack
            .push((virtual_key.clone(), "__main__".to_string()));
        let mut scan = ImportScan::default();
        self.scan_imports(
            &module,
            &source,
            &display,
            &importer_dir,
            &importer_dir,
            "__main__",
            "",
            &mut scan,
        );
        self.stack.pop();

        if scan.failed {
            return Err(self.diags.split_off(diags_before));
        }

        let index = self.units.len();
        self.units.push(LoadedModule {
            name: "__main__".to_string(),
            package: String::new(),
            display: file,
            source,
            module,
            templates,
            deps: scan.deps,
            deferred_deps: scan.deferred_deps,
            late: scan.late,
            deferred: scan.deferred,
            conditional_members: scan.conditional_members,
            star_imports: scan.star_imports,
            extensions: scan.extensions,
            run_calls: hydro.run_calls,
            run_def_names: hydro.run_def_names,
            run_def_offsets: hydro.run_def_offsets,
            provenance: hydro.provenance,
        });
        // The key is not registered in `loaded`: a session deliberately
        // compiles every fragment as a new unit, even when it reuses a
        // virtual filename such as `<stdin>`.
        debug_assert_eq!(self.units.len() - 1, index);
        Ok(index)
    }

    /// Loads `display` (keyed by the canonical `key`) and its module-level
    /// user imports. Nested imports are recorded but never loaded: they only
    /// run when their enclosing code executes.
    ///
    /// Returns the unit index of the module, or `None` when any diagnostic was
    /// produced for this subtree.
    fn load_file(
        &mut self,
        key: PathBuf,
        display: PathBuf,
        name: String,
        package: String,
        root: PathBuf,
    ) -> Option<usize> {
        if let Some(&index) = self.loaded.get(&key) {
            return Some(index);
        }
        if self.failed.contains(&key) {
            return None;
        }

        let source = match fs::read_to_string(&display) {
            Ok(source) => source,
            Err(error) => {
                let file = display.to_string_lossy();
                self.diags.push(
                    Diagnostic::new(
                        &file,
                        1,
                        1,
                        format!("cannot read module '{}': {error}", display.display()),
                    )
                    .with_code(codes::UNSUPPORTED)
                    .with_help("check the path and file permissions"),
                );
                self.failed.insert(key);
                return None;
            }
        };
        let file = display.to_string_lossy().into_owned();
        let (module, templates, hydro) = match self.parse_and_prepare(&source, &file, &display) {
            Ok(parsed) => parsed,
            Err(mut diagnostics) => {
                self.diags.append(&mut diagnostics);
                self.failed.insert(key);
                return None;
            }
        };

        self.stack.push((key.clone(), name.clone()));
        let mut scan = ImportScan::default();
        let importer_dir = display
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        self.scan_imports(
            &module,
            &source,
            &display,
            &importer_dir,
            &root,
            &name,
            &package,
            &mut scan,
        );
        self.stack.pop();

        if scan.failed {
            self.failed.insert(key);
            return None;
        }

        // A top-level package may name its submodules only through a
        // dynamic-import dispatch table (`pydantic._dynamic_imports`): the
        // literals are collected before the unit joins the program and loaded
        // immediately afterwards, so the submodules initialise after the
        // package body — exactly like `importlib.import_module` at
        // attribute-access time. Nested packages keep their tables lazy.
        let dynamic = dynamic_import_candidates(&module, &name, &package);
        // A package initializer names submodules that run after it, so they are
        // loaded once its unit exists. Any other unit (the entry script, a
        // plain module) imports vendored stdlib modules by name from its own
        // code: those units load first and the importer depends on them.
        let after_importer = !package.is_empty() && !package.contains('.') && package == name;
        if !after_importer && !dynamic.is_empty() {
            self.stack.push((key.clone(), name.clone()));
            for target in
                self.load_dynamic_import_modules(usize::MAX, &dynamic, &importer_dir, &root, false)
            {
                if !scan.deps.contains(&target) {
                    scan.deps.push(target);
                }
            }
            self.stack.pop();
        }

        let index = self.units.len();
        self.units.push(LoadedModule {
            name: name.clone(),
            package,
            display: file,
            source,
            module,
            templates,
            deps: scan.deps,
            deferred_deps: scan.deferred_deps,
            late: scan.late,
            deferred: scan.deferred,
            conditional_members: scan.conditional_members,
            star_imports: scan.star_imports,
            extensions: scan.extensions,
            run_calls: hydro.run_calls,
            run_def_names: hydro.run_def_names,
            run_def_offsets: hydro.run_def_offsets,
            provenance: hydro.provenance,
        });
        self.loaded.insert(key, index);
        self.by_name.insert(name, index);
        if after_importer {
            self.load_dynamic_import_modules(index, &dynamic, &importer_dir, &root, true);
        }
        Some(index)
    }

    /// Resolves `name` through the search path and loads it plus any package
    /// ancestors. Ancestors already being initialized are skipped: they are
    /// importable implicitly and their unit is finalized by the caller.
    fn load_named(&mut self, name: &str, importer_dir: &Path, module_root: &Path) -> NamedLoad {
        let roots = module_search_roots(importer_dir, module_root);
        let Some(chain) = resolve_module(&roots, name) else {
            if let Some(&index) = self.by_name.get(name) {
                return NamedLoad::Loaded(vec![index]);
            }
            return NamedLoad::Missing;
        };

        let mut loaded = Vec::with_capacity(chain.len());
        let total = chain.len();
        let final_namespace = chain.last().is_some_and(|module| module.namespace);
        for (position, resolved) in chain.into_iter().enumerate() {
            if resolved.namespace {
                // Namespace package: importable, but it has no body to
                // initialize. Its directory is already part of the search
                // path, so submodules resolve on their own.
                self.record_namespace(&resolved.name);
                continue;
            }
            let final_module = position + 1 == total;
            let key = fs::canonicalize(&resolved.path).unwrap_or_else(|_| resolved.path.clone());
            if let Some(&index) = self.by_name.get(&resolved.name) {
                loaded.push(index);
                continue;
            }
            if let Some(_start) = self.stack.iter().position(|(path, _)| path == &key) {
                if final_module {
                    // The module is initializing right now (an ancestor
                    // package or a genuine import cycle). CPython exposes the
                    // partially initialized module and binds members when the
                    // code that reads them runs; Hydro has the same observable
                    // contract by recording the name as *late*: the importer
                    // reads the target's global table at use time, the target
                    // is not linked as a dependency, and its single unit —
                    // loaded by the outer frame on the stack — provides the
                    // one-time initializer. Re-loading the file here would
                    // compile it twice and run its initializer twice.
                    return NamedLoad::InProgress;
                }
                // Package `__init__.py` currently initializing: its own unit
                // is the importer, so it must not be linked as a dependency.
                continue;
            }
            if self.failed.contains(&key) {
                return NamedLoad::Failed;
            }
            match self.load_file(
                key,
                resolved.path,
                resolved.name,
                resolved.package,
                resolved.root,
            ) {
                Some(index) => loaded.push(index),
                None => return NamedLoad::Failed,
            }
        }

        if loaded.is_empty() && !final_namespace {
            NamedLoad::Missing
        } else {
            // A final namespace package exists but contributes no unit, so
            // `Loaded` may be empty: the import succeeds without an
            // initializer.
            NamedLoad::Loaded(loaded)
        }
    }

    /// Loads the submodules a top-level package names only through
    /// dynamic-import dispatch.
    ///
    /// [`dynamic_import_candidates`] collects the relative names a top-level
    /// package initializer spells out in dispatch tables and call arguments
    /// (nested packages keep theirs lazy). Each one is resolved and loaded
    /// *after* the naming unit is registered: CPython runs
    /// `importlib.import_module` from `__getattr__` only once the package body
    /// has finished, so the discovered units must initialize after their
    /// package and before the program entry.
    ///
    /// The load is transactional per name: a module the frontend cannot read
    /// or parse is rolled back and stays a runtime `ModuleNotFoundError`,
    /// exactly like a module that was never discovered. A name that already
    /// has a unit — a static import or another dispatch table already linked
    /// it — is skipped, so it never compiles twice.
    ///
    /// Every newly loaded unit also depends on `importing`: the dispatch
    /// literal is read by code that runs after the naming module body, so the
    /// naming unit must initialize first even when the submodule does not
    /// import its package explicitly. The submodule's own static imports are
    /// ordinary dependency edges, and the topological pass keeps all of them.
    fn load_dynamic_import_modules(
        &mut self,
        importing: usize,
        candidates: &[String],
        importer_dir: &Path,
        module_root: &Path,
        after_importer: bool,
    ) -> Vec<usize> {
        let mut linked = Vec::new();
        for name in candidates {
            if self.by_name.contains_key(name) {
                continue;
            }
            let units_before = self.units.len();
            let diags_before = self.diags.len();
            let loaded_before: Vec<PathBuf> = self.loaded.keys().cloned().collect();
            let names_before: Vec<String> = self.by_name.keys().cloned().collect();
            let namespaces_before = self.namespaces.clone();
            let failed_before = self.failed.clone();
            let loaded = self.load_named(name, importer_dir, module_root);
            let succeeded =
                matches!(loaded, NamedLoad::Loaded(_)) && self.diags.len() == diags_before;
            if !succeeded {
                self.diags.truncate(diags_before);
                self.units.truncate(units_before);
                self.loaded.retain(|path, _| loaded_before.contains(path));
                self.by_name
                    .retain(|existing, _| names_before.contains(existing));
                self.namespaces = namespaces_before;
                self.failed = failed_before;
                continue;
            }
            if after_importer {
                for unit in self.units[units_before..].iter_mut() {
                    if !unit.deps.contains(&importing) {
                        unit.deps.push(importing);
                    }
                }
            } else if let Some(&unit) = self.by_name.get(name) {
                linked.push(unit);
            }
        }
        linked
    }

    /// Records a namespace package resolved by the search path.
    fn record_namespace(&mut self, name: &str) {
        if !self.namespaces.iter().any(|existing| existing == name) {
            self.namespaces.push(name.to_string());
        }
    }

    /// Loads a module whose absence is not an error (`from pkg import name`
    /// probes `pkg.name` before falling back to package attributes).
    fn probe_named(
        &mut self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
    ) -> Option<usize> {
        match self.load_named(name, importer_dir, module_root) {
            NamedLoad::Loaded(mut loaded) => loaded.pop(),
            NamedLoad::Missing | NamedLoad::Failed | NamedLoad::InProgress => None,
        }
    }

    /// Probes the `pkg.name` submodule of a module-level `from pkg import name`.
    ///
    /// The import machinery tries `pkg.name` as a module file/package before
    /// reading `name` as an attribute of `pkg`. When that file is initializing
    /// right now (an import cycle: `pkg.name` imported this unit, which is
    /// importing `pkg.name` back), no second unit is created but the name *is*
    /// a submodule, so it is recorded for late binding: the lowerer binds the
    /// module value itself — read through the registry once initialized —
    /// instead of falling back to a `pkg` attribute that CPython would never
    /// consult.
    fn probe_submodule(
        &mut self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
        scan: &mut ImportScan,
    ) -> Option<usize> {
        match self.load_named(name, importer_dir, module_root) {
            NamedLoad::Loaded(mut loaded) => loaded.pop(),
            NamedLoad::InProgress => {
                scan.record_late(name);
                None
            }
            NamedLoad::Missing | NamedLoad::Failed => None,
        }
    }

    /// Probes a `pkg.name` submodule inside a module-level conditional block.
    ///
    /// The branch may not run on this host (`if WINDOWS:` in `psutil`), so a
    /// target that resolves but cannot compile must not fail the program: the
    /// load is rolled back and the caller keeps a deferred runtime stub, which
    /// is only reached if the branch actually executes. An unconditional
    /// probe keeps the ordinary hard-failure semantics.
    fn probe_submodule_conditional(
        &mut self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
        scan: &mut ImportScan,
        conditional: bool,
    ) -> Option<usize> {
        if !conditional {
            return self.probe_submodule(name, importer_dir, module_root, scan);
        }
        let units_before = self.units.len();
        let diags_before = self.diags.len();
        let loaded_before: Vec<PathBuf> = self.loaded.keys().cloned().collect();
        let names_before: Vec<String> = self.by_name.keys().cloned().collect();
        let namespaces_before = self.namespaces.clone();
        let failed_before = self.failed.clone();
        let probed = self.probe_submodule(name, importer_dir, module_root, scan);
        if probed.is_none() && self.diags.len() > diags_before {
            self.diags.truncate(diags_before);
            self.units.truncate(units_before);
            self.loaded.retain(|path, _| loaded_before.contains(path));
            self.by_name
                .retain(|existing, _| names_before.contains(existing));
            self.namespaces = namespaces_before;
            self.failed = failed_before;
        }
        probed
    }

    /// Whether `from` (transitively) depends on `to` in the current unit graph.
    fn depends_on(&self, from: usize, to: usize) -> bool {
        let mut pending = vec![from];
        let mut seen = HashSet::new();
        while let Some(index) = pending.pop() {
            if !seen.insert(index) {
                continue;
            }
            if let Some(unit) = self.units.get(index) {
                if unit.deps.contains(&to) {
                    return true;
                }
                pending.extend(unit.deps.iter().copied());
            }
        }
        false
    }

    /// Whether every module-level import of `name` is already linked, native,
    /// vendored standard library, or itself a declaration-only site-packages
    /// or standard-library module whose dependencies are available. Used as a
    /// dry run so preloading never pulls a chain with missing third-party
    /// dependencies (for example `rich.pretty` -> `inspect`).
    ///
    /// The vendored standard library ships with Hydro, so a module resolved
    /// there is as available as a native spec regardless of whether its
    /// implementation is native or pure Python. Treating both the same keeps
    /// the preload decision independent of how a sibling import is served;
    /// a module that still fails to compile is rolled back by the caller's
    /// transactional probe.
    fn preload_dependencies_available(
        &self,
        name: &str,
        root: &Path,
        visiting: &mut HashSet<String>,
    ) -> bool {
        if hydro_ir::stdlib::module(name).is_some() || self.by_name.contains_key(name) {
            return true;
        }
        if !visiting.insert(name.to_string()) {
            return true;
        }
        let roots = module_search_roots(root, root);
        let Some(chain) = resolve_module(&roots, name) else {
            return false;
        };
        let Some(final_module) = chain.last() else {
            return false;
        };
        // Namespace packages have no file to parse and no body to preload.
        if final_module.namespace {
            return false;
        }
        // The vendored standard library is part of Hydro, so its modules are
        // always available; their own dependency chain is not a third-party
        // preload decision.
        if is_bundled_stdlib_path(&final_module.path) {
            visiting.remove(name);
            return true;
        }
        let Ok(source) = fs::read_to_string(&final_module.path) else {
            return false;
        };
        let Ok(ast::Mod::Module(module)) =
            rustpython_parser::parse(&source, Mode::Module, &final_module.path.to_string_lossy())
        else {
            return false;
        };
        let package = name.rsplit_once('.').map_or("", |(parent, _)| parent);
        for stmt in &module.body {
            let (level, module_name) = match stmt {
                ast::Stmt::Import(s) => {
                    for alias in &s.names {
                        if !self.preload_dependencies_available(alias.name.as_str(), root, visiting)
                        {
                            return false;
                        }
                    }
                    continue;
                }
                ast::Stmt::ImportFrom(s) => (
                    s.level.as_ref().map(|level| level.to_u32()).unwrap_or(0),
                    s.module.as_ref().map(|module| module.as_str()),
                ),
                _ => continue,
            };
            let module_name = if level == 0 {
                module_name.unwrap_or("").to_string()
            } else {
                let Ok(resolved) = lower::resolve_import_name(level, module_name, package) else {
                    return false;
                };
                resolved
            };
            if hydro_ir::stdlib::module(&module_name).is_some()
                || self.by_name.contains_key(&module_name)
                || resolves_to_bundled_stdlib(&module_name, root)
            {
                continue;
            }
            if !self.preloadable_nested_module(&module_name, root, root)
                || !self.preload_dependencies_available(&module_name, root, visiting)
            {
                return false;
            }
        }
        visiting.remove(name);
        true
    }

    /// Links site-packages and vendored standard-library modules that are
    /// referenced only from nested blocks.
    ///
    /// They are loaded after the importer graph is complete, so package cycles
    /// (`rich.console` <-> `rich.status`) are no longer initializing. Each
    /// candidate is transactional: a module that triggers diagnostics stays
    /// deferred and leaves the loader state untouched.
    ///
    /// The vendored standard library ships with Hydro, so a nested import of
    /// one of its pure-Python modules (`doctest` from `load_tests`) has the
    /// same problem as a nested site-package import: no runtime compiler can
    /// load it, and the deferred stub would raise `ModuleNotFoundError` even
    /// though the module is bundled. Such a candidate is gated by the same
    /// declaration-only body rule and dependency dry run as a site module, so
    /// ordinary project compiles only pull in modules a nested block names.
    ///
    /// A deferred module may already be linked through another path (a static
    /// import, another package's preload, a dynamic-import candidate). Those
    /// importers still carry a runtime stub, so their edges are added and the
    /// stubs dropped first: the function body must bind the linked module, not
    /// look it up at call time, when its initializer may not have run.
    fn preload_deferred_modules(&mut self, root: &Path) {
        self.preload_deferred_modules_inner(root, true, 0);
    }

    /// Deferred preload for the incremental session compiler.
    ///
    /// Sessions address already-lowered units by their index in `units` (their
    /// exports, exports metadata and function ids are kept per position), so
    /// this variant appends newly loaded units instead of reordering them like
    /// [`Self::preload_deferred_modules`] does for a whole-file check, and only
    /// touches the units of the current fragment (`first_new_unit..`): a
    /// fragment that later fails is rolled back by truncation, so an earlier
    /// unit must never gain an edge to a unit that rollback removes. The
    /// caller lowers the fragment's units in dependency order, so an appended
    /// module is lowered before the units that import it.
    pub(crate) fn preload_deferred_modules_appended(&mut self, root: &Path, first_new_unit: usize) {
        self.preload_deferred_modules_inner(root, false, first_new_unit);
    }

    fn preload_deferred_modules_inner(&mut self, root: &Path, reorder: bool, only_from: usize) {
        let old_len = self.units.len();
        self.link_already_linked_deferred_modules(root, only_from);
        let candidates: Vec<String> = self.units[only_from..]
            .iter()
            .flat_map(|unit| {
                // `test.support` keeps its function-local imports of optional
                // stdlib packages in the deferred list (see `scan_stmts`), as
                // does a `sys.argv`-dispatched script. Do not pull those into
                // the program eagerly.
                let lazy_script =
                    unit.name == "__main__" && lower::dispatches_from_sys_argv(&unit.module.body);
                let lazy_support = lazy_stdlib_nested_unit(&unit.name);
                unit.deferred.iter().filter_map(move |(module, _)| {
                    if lazy_script || (lazy_support && test_support_lazy_target(module)) {
                        None
                    } else {
                        Some(module.clone())
                    }
                })
            })
            .filter(|module| {
                let basic = !self.by_name.contains_key(module)
                    && hydro_ir::stdlib::module(module).is_none()
                    && !native_provides_child(module)
                    && self.preloadable_nested_module(module, root, root);
                basic && self.preload_dependencies_available(module, root, &mut HashSet::new())
            })
            .collect();
        for module in candidates {
            let units_before = self.units.len();
            let diags_before = self.diags.len();
            let loaded_before: Vec<PathBuf> = self.loaded.keys().cloned().collect();
            let names_before: Vec<String> = self.by_name.keys().cloned().collect();
            let loaded = self.probe_named(&module, root, root);
            if self.diags.len() > diags_before {
                self.diags.truncate(diags_before);
                self.units.truncate(units_before);
                self.loaded.retain(|path, _| loaded_before.contains(path));
                self.by_name.retain(|name, _| names_before.contains(name));
                continue;
            }
            let Some(index) = loaded else {
                continue;
            };
            let importers: Vec<usize> = self
                .units
                .iter()
                .enumerate()
                .filter(|(importer, unit)| {
                    *importer >= only_from
                        && unit
                            .deferred
                            .iter()
                            .any(|(deferred, _)| deferred == &module)
                })
                .map(|(index, _)| index)
                .collect();
            for importer in importers {
                // Adding the edge makes the loaded exports visible to the
                // lowerer. Skip only if it would introduce a dependency cycle
                // (the nested import then keeps its runtime stub).
                if !self.depends_on(index, importer) {
                    if !self.units[importer].deps.contains(&index) {
                        self.units[importer].deps.push(index);
                        self.units[importer].deferred_deps.push(index);
                    }
                    self.units[importer]
                        .deferred
                        .retain(|(deferred, _)| deferred != &module);
                }
            }
        }
        if reorder && self.units.len() > old_len {
            self.reorder_preloaded(old_len);
        }
    }

    /// Turns a deferred stub into a dependency edge when its module is already
    /// linked.
    ///
    /// The module value may still be unregistered when the importing function
    /// runs (`pydantic.plugin._schema_validator` imports `._loader` from
    /// `create_schema_validator`, which the package can call before `_loader`
    /// initializes), so the stub must become a compile-time binding. Only
    /// third-party site modules and vendored standard-library modules are
    /// rewired: project modules keep the deferred semantics of conditional
    /// module-level imports. A cycle keeps the stub: the module is on the same
    /// initialization path and the runtime lookup is the only safe form.
    ///
    /// A `from <base> import <member>` pair whose member names a submodule that
    /// is not linked is left deferred: the base edge alone would make the
    /// lowerer treat the member as a package attribute and reject the program
    /// (`pydantic/main.py` -> `from .deprecated import parse`). The submodule's
    /// own deferred record is what the preload and the lowerer fallback use.
    fn link_already_linked_deferred_modules(&mut self, root: &Path, only_importers_from: usize) {
        let mut links: Vec<(usize, usize, String, Option<String>)> = Vec::new();
        for (importer, unit) in self.units.iter().enumerate().skip(only_importers_from) {
            for (module, member) in &unit.deferred {
                let Some(&index) = self.by_name.get(module) else {
                    continue;
                };
                if index == importer
                    || !is_preloadable_module_path(Path::new(&self.units[index].display))
                    || self.depends_on(index, importer)
                {
                    continue;
                }
                if let Some(member) = member {
                    if self.deferred_pair_names_unlinked_submodule(module, member, root) {
                        continue;
                    }
                }
                links.push((index, importer, module.clone(), member.clone()));
            }
        }
        for (index, importer, module, member) in links {
            // The edge makes the module's exports visible to the lowerer;
            // dropping the stub then binds the name statically.
            if !self.units[importer].deps.contains(&index) {
                self.units[importer].deps.push(index);
                self.units[importer].deferred_deps.push(index);
            }
            self.units[importer]
                .deferred
                .retain(|(deferred, existing)| {
                    deferred != &module || existing.as_deref() != member.as_deref()
                });
        }
    }

    /// Whether a deferred `from <module> import <member>` pair names a
    /// submodule that exists on the search path but is not linked yet.
    ///
    /// Such a pair must keep its runtime permission: the submodule is the real
    /// import target, and only its own deferred record can be consumed by a
    /// preload.
    fn deferred_pair_names_unlinked_submodule(
        &self,
        module: &str,
        member: &str,
        root: &Path,
    ) -> bool {
        let full = format!("{module}.{member}");
        !self.by_name.contains_key(&full)
            && resolve_module(&module_search_roots(root, root), &full).is_some()
    }

    /// Links Python modules that a compiled extension's initializer imports.
    ///
    /// A C extension's `PyInit_*` runs `IMPORT_GLOBAL`-style imports that no
    /// Python source statement names: NumPy's `_multiarray_umath` imports
    /// `numpy.exceptions`, `numpy._globals`, `numpy._core._exceptions` and
    /// `numpy._core.printoptions` while it initializes. Hydro has no runtime
    /// Python compiler, so those modules must already be linked.
    ///
    /// For every extension a unit imports, the loader walks the extension's
    /// package chain (the directory holding the shared object, then each
    /// ancestor that has an `__init__.py`) and adds a dependency edge from the
    /// importing unit to every sibling module in those directories. Siblings
    /// that are not linked yet are preloaded when they have no imports of their
    /// own (a declaration-only module, safe to run early); a preload that
    /// produces diagnostics is rolled back transactionally. Cycles are skipped
    /// (for example `numpy._core.numeric` imports `umath`, so it cannot be
    /// ordered before it).
    ///
    /// Standard-library modules an extension imports the same way
    /// (`tree_sitter._binding` asks for `enum`) are linked from the names its
    /// shared object carries; see [`Self::extension_stdlib_imports`].
    fn preload_extension_support_modules(&mut self, root: &Path) {
        let jobs: Vec<(usize, String, PathBuf)> = self
            .units
            .iter()
            .enumerate()
            .flat_map(|(index, unit)| {
                unit.extensions
                    .iter()
                    .map(move |(module, path)| (index, module.clone(), PathBuf::from(path)))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let old_len = self.units.len();
        // Directory scans are shared: several units often import different
        // extensions of the same package (`numpy._core`), and the ancestor
        // package directory repeats for every job.
        let mut scanned: std::collections::HashMap<(PathBuf, String), Vec<usize>> =
            std::collections::HashMap::new();
        let mut stdlib: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        for (importer, module, path) in jobs {
            let linked = match stdlib.get(&path) {
                Some(linked) => linked.clone(),
                None => {
                    let linked = self.extension_stdlib_imports(&path, root);
                    stdlib.insert(path.clone(), linked.clone());
                    linked
                }
            };
            self.link_extension_support(importer, linked);
            let Some(directory) = path.parent().map(Path::to_path_buf) else {
                continue;
            };
            // Dotted package of the extension (`numpy._core` for
            // `numpy._core._multiarray_umath`).
            let mut prefix = match module.rsplit_once('.') {
                Some((prefix, _)) => prefix.to_string(),
                None => continue,
            };
            let mut directory = directory;
            loop {
                let key = (directory.clone(), prefix.clone());
                let support: Vec<usize> = if let Some(cached) = scanned.get(&key).cloned() {
                    cached
                } else {
                    let support = self.scan_extension_support(&directory, &prefix, root);
                    scanned.insert(key, support.clone());
                    support
                };
                self.link_extension_support(importer, support);
                if !directory.join("__init__.py").is_file()
                    && !directory.join("__init__.hy").is_file()
                {
                    break;
                }
                let Some(parent) = directory.parent() else {
                    break;
                };
                let Some((outer, _)) = prefix.rsplit_once('.') else {
                    break;
                };
                directory = parent.to_path_buf();
                prefix = outer.to_string();
            }
        }
        if self.units.len() > old_len {
            self.reorder_preloaded(old_len);
        }
    }

    /// Orders `support` before the unit that loads the extension.
    fn link_extension_support(&mut self, importer: usize, support: Vec<usize>) {
        for index in support {
            if index == importer || self.units[importer].deps.contains(&index) {
                continue;
            }
            // A cycle means the support module already depends on the importer
            // (or on a unit ordered after it); keep the original order then,
            // exactly like the deferred preload.
            if self.depends_on(index, importer) {
                continue;
            }
            self.units[importer].deps.push(index);
        }
    }

    /// Vendored standard-library modules the shared object at `path` imports.
    ///
    /// `PyImport_ImportModule("enum")` leaves the module name in the binary as
    /// a NUL-terminated string, and so does the member that is read from the
    /// module next. Both must be present: words like `copy` or `test` alone
    /// are common in binaries and would link modules nobody imports. An
    /// extension without a `PyImport_Import*` symbol imports nothing; the
    /// keyword tables of a tree-sitter grammar would otherwise link `this`.
    fn extension_stdlib_imports(&mut self, path: &Path, root: &Path) -> Vec<usize> {
        let Some(stdlib) = bundled_stdlib_root() else {
            return Vec::new();
        };
        // An unreadable extension is reported by the loader at run time.
        let Ok(binary) = fs::read(path) else {
            return Vec::new();
        };
        let strings: HashSet<&str> = binary
            .split(|&byte| byte == 0)
            .filter_map(|text| std::str::from_utf8(text).ok())
            .filter(|text| is_dotted_name(text))
            .collect();
        if !strings
            .iter()
            .any(|name| name.starts_with("PyImport_Import"))
        {
            return Vec::new();
        }
        let mut names: Vec<&str> = strings
            .iter()
            .copied()
            .filter(|name| hydro_ir::stdlib::module(name).is_none())
            .filter(|name| {
                resolve_module(std::slice::from_ref(&stdlib), name)
                    .and_then(|chain| chain.last().map(|module| module.path.clone()))
                    .is_some_and(|source| defines_any(&source, name, &strings))
            })
            .collect();
        names.sort_unstable();
        names
            .into_iter()
            .filter_map(|name| match self.by_name.get(name) {
                Some(&index) => Some(index),
                None => self.probe_or_roll_back(name, root, root),
            })
            .collect()
    }

    /// Loads `name`, or leaves the loader unchanged when it does not compile:
    /// the module then keeps its runtime stub instead of failing the program.
    fn probe_or_roll_back(
        &mut self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
    ) -> Option<usize> {
        let units_before = self.units.len();
        let diags_before = self.diags.len();
        let loaded_before: Vec<PathBuf> = self.loaded.keys().cloned().collect();
        let names_before: Vec<String> = self.by_name.keys().cloned().collect();
        let loaded = self.probe_named(name, importer_dir, module_root);
        if self.diags.len() > diags_before {
            self.diags.truncate(diags_before);
            self.units.truncate(units_before);
            self.loaded.retain(|path, _| loaded_before.contains(path));
            self.by_name.retain(|name, _| names_before.contains(name));
            return None;
        }
        loaded
    }

    /// Support modules of one package directory: the plain `.py` siblings,
    /// preloading the ones that are not linked yet and have no imports of
    /// their own.
    fn scan_extension_support(
        &mut self,
        directory: &Path,
        prefix: &str,
        root: &Path,
    ) -> Vec<usize> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension().and_then(|extension| extension.to_str()) != Some("py") {
                    return None;
                }
                let stem = path.file_stem()?.to_str()?;
                // Package initializers are units already (or the importer
                // itself); only plain submodules are support candidates.
                if stem == "__init__" {
                    return None;
                }
                Some(format!("{prefix}.{stem}"))
            })
            .collect();
        names.sort();
        let mut support = Vec::with_capacity(names.len());
        for name in names {
            if let Some(&index) = self.by_name.get(&name) {
                support.push(index);
                continue;
            }
            if !self.import_free_module_with(&name, directory, root, false) {
                continue;
            }
            let loaded = self.probe_or_roll_back(&name, directory, root);
            if let Some(index) = loaded {
                support.push(index);
            }
        }
        support
    }

    /// Stable topological order of the units, dependencies first.
    ///
    /// Load order already places dependencies before their importers, so an
    /// existing program keeps its exact order. Edges added after the scan
    /// (extension support modules, deferred preloads) may point backwards;
    /// this pass honours them while keeping the entry module last. A cycle
    /// never traps units: those it cannot place keep their current order.
    fn sort_units_by_dependencies(&mut self, entry: usize) {
        let count = self.units.len();
        if count < 2 || entry >= count {
            return;
        }
        let mut indegree = vec![0usize; count];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); count];
        for (index, unit) in self.units.iter().enumerate() {
            let mut seen: Vec<usize> = Vec::new();
            for &dep in &unit.deps {
                if dep >= count || dep == index || seen.contains(&dep) {
                    continue;
                }
                seen.push(dep);
                indegree[index] += 1;
                dependents[dep].push(index);
            }
        }
        let mut ready: std::collections::BinaryHeap<std::cmp::Reverse<usize>> = (0..count)
            .filter(|&index| index != entry && indegree[index] == 0)
            .map(std::cmp::Reverse)
            .collect();
        let mut order: Vec<usize> = Vec::with_capacity(count);
        let mut placed = vec![false; count];
        while let Some(std::cmp::Reverse(index)) = ready.pop() {
            order.push(index);
            placed[index] = true;
            for &dependent in &dependents[index] {
                indegree[dependent] -= 1;
                if indegree[dependent] == 0 && dependent != entry {
                    ready.push(std::cmp::Reverse(dependent));
                }
            }
        }
        for (index, is_placed) in placed.iter().enumerate() {
            if index != entry && !*is_placed {
                order.push(index);
            }
        }
        order.push(entry);
        if order
            .iter()
            .enumerate()
            .all(|(position, &index)| position == index)
        {
            return;
        }
        let mut new_index = vec![0usize; count];
        for (position, &index) in order.iter().enumerate() {
            new_index[index] = position;
        }
        let mut slots: Vec<Option<LoadedModule>> = self.units.drain(..).map(Some).collect();
        let mut reordered: Vec<LoadedModule> = Vec::with_capacity(count);
        for &index in &order {
            reordered.push(slots[index].take().expect("unit"));
        }
        for unit in &mut reordered {
            unit.deps = unit.deps.iter().map(|dep| new_index[*dep]).collect();
            unit.deps.sort_unstable();
            unit.deps.dedup();
            unit.deferred_deps = unit
                .deferred_deps
                .iter()
                .map(|dep| new_index[*dep])
                .collect();
            unit.deferred_deps.sort_unstable();
            unit.deferred_deps.dedup();
        }
        let by_name = std::mem::take(&mut self.by_name);
        for (name, index) in by_name {
            self.by_name.insert(name, new_index[index]);
        }
        let loaded = std::mem::take(&mut self.loaded);
        for (path, index) in loaded {
            self.loaded.insert(path, new_index[index]);
        }
        self.units = reordered;
    }

    /// Places modules loaded after the entry module before the earliest unit
    /// that references them, then moves the entry back to the end.
    ///
    /// Lowering is single-pass in unit order: an importer can only see exports
    /// of modules lowered before it. The loaded modules keep their own load
    /// order (dependencies first), and the insertion point is pushed behind
    /// every already-existing dependency.
    ///
    /// Every preload pass starts with the entry unit last (module loading
    /// leaves it there and this function returns it there), so the entry of the
    /// pass is `old_len - 1`. That index is derived here instead of being
    /// passed in: a caller's entry index goes stale as soon as an earlier pass
    /// reordered the units, and a stale index would overlap the old and new
    /// ranges and drop a unit (`old unit` panic). The three consumed ranges —
    /// `..old_len - 1`, `old_len - 1` and `old_len..` — partition every slot,
    /// so each unit is taken exactly once.
    fn reorder_preloaded(&mut self, old_len: usize) {
        let old_entry = old_len - 1;
        let new_count = self.units.len() - old_len;
        if new_count == 0 {
            return;
        }
        let mut insert = self.units[..old_len]
            .iter()
            .position(|unit| unit.deps.iter().any(|dep| *dep >= old_len))
            .unwrap_or(old_len - 1);
        loop {
            let mut changed = false;
            for unit in &self.units[old_len..] {
                for dep in &unit.deps {
                    if *dep < old_len && *dep != old_entry && *dep >= insert {
                        insert = dep + 1;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let old_units_len = old_len - 1;
        insert = insert.min(old_units_len);

        let mut slots: Vec<Option<LoadedModule>> = self.units.drain(..).map(Some).collect();
        let entry_unit = slots[old_entry].take().expect("entry unit");
        let new_units: Vec<LoadedModule> = slots[old_len..]
            .iter_mut()
            .map(|slot| slot.take().expect("preloaded unit"))
            .collect();
        let mut old_units: Vec<Option<LoadedModule>> = slots[..old_units_len]
            .iter_mut()
            .map(|slot| slot.take())
            .collect();
        let mut ordered: Vec<LoadedModule> = Vec::with_capacity(old_len + new_count);
        for unit in old_units.iter_mut().take(insert) {
            ordered.push(unit.take().expect("old unit"));
        }
        ordered.extend(new_units);
        for unit in old_units.iter_mut().skip(insert) {
            ordered.push(unit.take().expect("old unit"));
        }
        ordered.push(entry_unit);

        let map = |index: usize| -> usize {
            if index == old_entry {
                old_len + new_count - 1
            } else if index >= old_len {
                insert + (index - old_len)
            } else if index >= insert {
                index + new_count
            } else {
                index
            }
        };
        for unit in &mut ordered {
            unit.deps = unit.deps.iter().map(|dep| map(*dep)).collect();
            unit.deferred_deps = unit.deferred_deps.iter().map(|dep| map(*dep)).collect();
        }
        let by_name = std::mem::take(&mut self.by_name);
        for (name, index) in by_name {
            self.by_name.insert(name, map(index));
        }
        let loaded = std::mem::take(&mut self.loaded);
        for (path, index) in loaded {
            self.loaded.insert(path, map(index));
        }
        self.units = ordered;
    }

    /// Whether the final module file for `name` has no imports of its own.
    /// These data-only modules are safe to preload during scanning, even while
    /// another package module is still initializing.
    fn import_free_module(&self, name: &str, importer_dir: &Path, module_root: &Path) -> bool {
        self.import_free_module_with(name, importer_dir, module_root, true)
    }

    /// [`Self::import_free_module`] with the site-tree gate made explicit.
    ///
    /// The scan only preloads modules from third-party site trees, but a
    /// module sitting next to a compiled extension is part of that extension's
    /// package even when the tree has another name (a vendored dependency, or
    /// the project itself): the extension's initializer may import it, so the
    /// support scan accepts it regardless.
    fn import_free_module_with(
        &self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
        require_site: bool,
    ) -> bool {
        let roots = module_search_roots(importer_dir, module_root);
        let Some(chain) = resolve_module(&roots, name) else {
            return false;
        };
        let Some(final_module) = chain.last() else {
            return false;
        };
        // Namespace packages have no file to parse and no body to preload.
        if final_module.namespace {
            return false;
        }
        if require_site && !is_site_package_path(&final_module.path) {
            return false;
        }
        let Ok(source) = fs::read_to_string(&final_module.path) else {
            return false;
        };
        let Ok(ast::Mod::Module(module)) =
            rustpython_parser::parse(&source, Mode::Module, &final_module.path.to_string_lossy())
        else {
            return false;
        };
        module
            .body
            .iter()
            .all(|stmt| !matches!(stmt, ast::Stmt::Import(_) | ast::Stmt::ImportFrom(_)))
    }

    /// Whether a nested import of a preloadable module may be linked.
    ///
    /// Third-party site modules and vendored standard-library modules qualify:
    /// both ship modules an importer does not own. A module whose body only
    /// declares names, definitions and data bindings (see
    /// [`preloadable_body_stmt`]) has an initializer the compiler can run early
    /// without changing observable behavior; its imports are checked separately
    /// by [`Self::preload_dependencies_available`], and a load that produces
    /// diagnostics is rolled back transactionally. Modules with dynamic
    /// control flow or call statements stay deferred so optional dependency
    /// graphs keep their lazy semantics.
    ///
    /// Data bindings are included generically: `pydantic.plugin._loader`
    /// binds its plugin cache and entry-point group with annotated
    /// assignments before `get_plugins` is imported from a function body, and
    /// Hydro has no runtime compiler, so leaving such a module deferred turns
    /// the function-level import into a guaranteed `ModuleNotFoundError`.
    fn preloadable_nested_module(
        &self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
    ) -> bool {
        let roots = module_search_roots(importer_dir, module_root);
        let Some(chain) = resolve_module(&roots, name) else {
            return false;
        };
        let Some(final_module) = chain.last() else {
            return false;
        };
        // Namespace packages have no file to parse and no body to preload.
        if final_module.namespace {
            return false;
        }
        if !is_preloadable_module_path(&final_module.path) {
            return false;
        }
        // The vendored standard library and `PYTHONPATH` trees are trusted
        // import roots whose modules must be compiled for a nested import to
        // resolve at all (there is no runtime compiler). Their bodies may bind
        // data with calls (`testcodec` builds its maps with
        // `codecs.make_identity_dict`), so the declaration-only gate that
        // protects third-party trees does not apply. A tree that is also the
        // site-packages root keeps the stricter site rule: the test runners put
        // that same tree on `PYTHONPATH`, and eagerly executing an arbitrary
        // third-party module merely because a never-called function names it
        // would break CPython's lazy-import semantics.
        let trusted = is_bundled_stdlib_path(&final_module.path)
            || (is_pythonpath_path(&final_module.path)
                && !is_site_package_path(&final_module.path));
        let Ok(source) = fs::read_to_string(&final_module.path) else {
            return false;
        };
        let Ok(ast::Mod::Module(module)) =
            rustpython_parser::parse(&source, Mode::Module, &final_module.path.to_string_lossy())
        else {
            return false;
        };
        if !trusted
            && !module
                .body
                .iter()
                .all(|stmt| preloadable_body_stmt(stmt, name))
        {
            return false;
        }
        // A body that raises while it initializes must keep CPython's lazy
        // import semantics; running it eagerly would fail the whole program.
        if import_time_raise(&module.body) {
            return false;
        }
        // Preloading the target while the importer is still on the load stack
        // is a false cycle when the target's *module body* imports the
        // importer back: the target would record the importer as still
        // initializing (a `late` module) and so could never statically read
        // its exports. `pyparsing.exceptions` imports `.core` from a method
        // while `core` does `from .exceptions import *` at module level; the
        // nested import must not pull `core` in ahead of the module that
        // imports it, so leave the nested binding deferred and let the
        // ordinary module-level import load it in dependency order.
        let mut imports = Vec::new();
        collect_initializer_imports(&module.body, name, &final_module.package, &mut imports);
        let ancestor = |module: &str| {
            name.len() > module.len()
                && name.starts_with(module)
                && name.as_bytes().get(module.len()) == Some(&b'.')
        };
        // A late *ancestor* package is handled by the initializer-order pass,
        // which runs the package body first; only a non-ancestor importer on
        // the stack would become a `late` module with unknown exports.
        let false_cycle = imports.iter().any(|(module, _)| {
            !ancestor(module) && self.stack.iter().any(|(_, frame)| frame == module)
        });
        !false_cycle
    }

    /// Whether the bundled standard-library module `name` raises while its
    /// body initializes.
    ///
    /// A nested relative import is linked eagerly, which runs the target's
    /// body at startup; a module that refuses to import on this platform (a
    /// capability guard such as `multiprocessing.popen_forkserver`) must keep
    /// its lazy semantics instead.
    fn bundled_module_raises_at_import(
        &self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
    ) -> bool {
        let roots = module_search_roots(importer_dir, module_root);
        let Some(chain) = resolve_module(&roots, name) else {
            return false;
        };
        let Some(final_module) = chain.last() else {
            return false;
        };
        if final_module.namespace || !is_bundled_stdlib_path(&final_module.path) {
            return false;
        }
        let Ok(source) = fs::read_to_string(&final_module.path) else {
            return false;
        };
        let Ok(ast::Mod::Module(module)) =
            rustpython_parser::parse(&source, Mode::Module, &final_module.path.to_string_lossy())
        else {
            return false;
        };
        import_time_raise(&module.body)
    }

    /// Links a module imported by a module-level `try` body.
    ///
    /// Also the loader for a nested import of a bundled standard-library
    /// source (see [`Self::link_bundled_stdlib_import`]): both cases may only
    /// move an initializer earlier when the body is declaration-only, and both
    /// roll the load back on any diagnostic.
    ///
    /// The import runs in normal execution order, so a module that resolves
    /// and compiles can become a regular dependency; its initializer then runs
    /// once, before the importer, exactly like an eager import. Anything that
    /// cannot be linked (absent module, compile diagnostics, a cycle) leaves
    /// the binding to the runtime, which raises `ModuleNotFoundError` for a
    /// missing module and `ImportError` for a missing member, and the enclosing
    /// `except ImportError` handles it. The load is transactional: a failed
    /// attempt restores every loader table.
    fn optional_import(
        &mut self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
        scan: &mut ImportScan,
    ) -> bool {
        if native_without_source(name) {
            return true;
        }
        if native_provides_child(name) {
            // The child is a native attribute of its parent, not a compilable
            // vendored unit.
            return true;
        }
        if let Some(&index) = self.by_name.get(name) {
            if !scan.deps.contains(&index) {
                scan.deps.push(index);
            }
            return true;
        }
        if !self.optional_preloadable(name, importer_dir, module_root) {
            return false;
        }
        let units_before = self.units.len();
        let diags_before = self.diags.len();
        let loaded_before: Vec<PathBuf> = self.loaded.keys().cloned().collect();
        let names_before: Vec<String> = self.by_name.keys().cloned().collect();
        let namespaces_before = self.namespaces.clone();
        let failed_before = self.failed.clone();
        let loaded = self.load_named(name, importer_dir, module_root);
        let succeeded = matches!(&loaded, NamedLoad::Loaded(_)) && self.diags.len() == diags_before;
        if !succeeded {
            self.diags.truncate(diags_before);
            self.units.truncate(units_before);
            self.loaded.retain(|path, _| loaded_before.contains(path));
            self.by_name.retain(|name, _| names_before.contains(name));
            self.namespaces = namespaces_before;
            self.failed = failed_before;
            return false;
        }
        if let NamedLoad::Loaded(loaded) = loaded {
            for index in loaded {
                if !scan.deps.contains(&index) {
                    scan.deps.push(index);
                }
            }
        }
        true
    }

    /// Whether a module named by a module-level `try` import is safe to link
    /// eagerly.
    ///
    /// Linking runs the module initializer before the importer, so only
    /// modules whose body has no control flow and no extension import are
    /// accepted. The statement whitelist (imports, definitions, assignments,
    /// docstrings and statically dead guards) covers ordinary package helper
    /// modules while keeping optional dependency graphs and extension loaders
    /// lazy; everything else stays deferred and reports `ModuleNotFoundError`
    /// at runtime. An extension import would otherwise move the loader failure
    /// outside the `try`, where the handler could not see it.
    fn optional_preloadable(&self, name: &str, importer_dir: &Path, module_root: &Path) -> bool {
        let roots = module_search_roots(importer_dir, module_root);
        let Some(chain) = resolve_module(&roots, name) else {
            return false;
        };
        let Some(final_module) = chain.last() else {
            return false;
        };
        if final_module.namespace {
            return false;
        }
        let Ok(source) = fs::read_to_string(&final_module.path) else {
            return false;
        };
        let Ok(ast::Mod::Module(module)) =
            rustpython_parser::parse(&source, Mode::Module, &final_module.path.to_string_lossy())
        else {
            return false;
        };
        let package = final_module.package.as_str();
        // The `try` body runs on every run, so linking a resolvable target is
        // faithful unless the target can refuse to import (an
        // initialization-time `raise`) or needs an extension loader. Control
        // flow is allowed: the target's own `if`/`try` statements execute at
        // import time in CPython too, and deferring such a module would leave
        // the runtime to interpret its source (losing compiled-module identity
        // and frame metadata).
        !import_time_raise(&module.body)
            && optional_target_linkable(&final_module.path, package, &module.body)
    }

    /// Links a module named by a *nested* import when it lives in the
    /// vendored standard library.
    ///
    /// Hydro ships those sources, so a function-local `import copy` compiles
    /// like a module-level import instead of falling back to the runtime
    /// import stub (there is no runtime source compiler). The same narrow
    /// body rule as a module-level `try` import keeps observable initializer
    /// work lazy, and the load is transactional: a stdlib module the frontend
    /// cannot compile keeps its deferred stub and its diagnostics are
    /// discarded.
    ///
    /// Returns `false` for native modules (the caller's spec path handles
    /// them) and for every module outside the bundled tree, leaving
    /// third-party and project imports exactly as lazy as before.
    ///
    /// A linked target may read the module being scanned at *its* module level
    /// (`test/support/script_helper.py` imports `test.support.import_helper`
    /// while `import_helper` imports `script_helper` from a function). The
    /// edge is recorded as a nested dependency, so the initializer order may
    /// keep the importer first — the import statement only runs when the
    /// enclosing function is called, after the importer's body finished.
    fn link_bundled_stdlib_import(
        &mut self,
        name: &str,
        importer_dir: &Path,
        module_root: &Path,
        scan: &mut ImportScan,
    ) -> bool {
        if native_without_source(name) {
            return false;
        }
        if native_provides_child(name) {
            // The parent module materialises this child at run time; there is
            // no vendored unit to link. Keep the nested import deferred so a
            // platform-only body that never runs does not compile the parent's
            // pure-Python initializer.
            return false;
        }
        let roots = module_search_roots(importer_dir, module_root);
        let Some(chain) = resolve_module(&roots, name) else {
            return false;
        };
        let Some(final_module) = chain.last() else {
            return false;
        };
        if final_module.namespace || !is_bundled_stdlib_path(&final_module.path) {
            return false;
        }
        // The same narrow body rule as a module-level `try` import: only a
        // module whose initializer is declarations and imports is preloaded,
        // and the load is transactional so an uncompilable source keeps its
        // deferred stub.
        let units_before = self.units.len();
        if !self.optional_import(name, importer_dir, module_root, scan) {
            return false;
        }
        for index in units_before..self.units.len() {
            if !scan.deferred_deps.contains(&index) {
                scan.deferred_deps.push(index);
            }
        }
        // `optional_import` reuses a module that an earlier unit already
        // linked, so no new unit is appended and the loop above records
        // nothing. The edge is still a nested-import edge: another nested
        // import may have run first, and the reused target can read *this*
        // unit at its module level, so it must stay relaxable. Without the
        // marker the edge is treated as hard and the ordering pass can place
        // the target before the module it needs.
        if let Some(&index) = self.by_name.get(name) {
            if !scan.deferred_deps.contains(&index) {
                scan.deferred_deps.push(index);
            }
        }
        true
    }

    /// Links the target of a function-local relative import.
    ///
    /// The statement names a module inside the importing package, so the
    /// compiler already has its source and can compile it like a module-level
    /// import: the binding becomes a static module/global reference instead of
    /// a runtime stub (Hydro has no runtime Python compiler, so a deferred
    /// stub of a project or vendored-stdlib module can never succeed). Every
    /// load is transactional: a target that does not exist, cannot parse or
    /// fails to compile is rolled back and the statement keeps its deferred
    /// stub, so a body that never runs cannot fail the program.
    ///
    /// Returns whether the whole statement was linked. `module_name` is the
    /// resolved base module; the aliases that name real submodules
    /// (`from . import sub`, `from .pkg import sub`) are loaded too.
    fn link_nested_relative_import(
        &mut self,
        module_name: &str,
        import: &ast::StmtImportFrom,
        importer_dir: &Path,
        root: &Path,
        scan: &mut ImportScan,
        current: &str,
    ) -> bool {
        if !self.link_relative_target(module_name, importer_dir, root, scan, Some(current)) {
            return false;
        }
        for alias in &import.names {
            if alias.name.as_str() == "*" {
                continue;
            }
            let full = format!("{module_name}.{}", alias.name);
            let exists = self.by_name.contains_key(&full)
                || resolve_module(&module_search_roots(importer_dir, root), &full).is_some();
            if !exists {
                continue;
            }
            // The submodule is initializing right now because it imported this
            // unit back (`PIL.Image` imports `ImageFilter`, which imports
            // `Image` from a method). No dependency edge is possible without a
            // cycle, but the target is a linked unit of this program: keep the
            // binding as a deferred module stub so the lowerer binds the module
            // value from the registry at call time instead of rejecting the
            // missing package attribute.
            if self
                .stack
                .iter()
                .any(|(_, frame)| frame.as_str() == full.as_str())
            {
                scan.record_deferred(&full, None);
                continue;
            }
            if !self.link_relative_target(&full, importer_dir, root, scan, None) {
                return false;
            }
        }
        true
    }

    /// Loads one module named by a function-local relative import, keeping the
    /// runtime stub when the load fails (see
    /// [`Self::link_nested_relative_import`]).
    ///
    /// `skip_if_initializing` names the importer's own package: its unit is
    /// still being scanned, so it is available but must not become a
    /// dependency (that would look like a cycle).
    fn link_relative_target(
        &mut self,
        name: &str,
        importer_dir: &Path,
        root: &Path,
        scan: &mut ImportScan,
        skip_if_initializing: Option<&str>,
    ) -> bool {
        if native_without_source(name) {
            return true;
        }
        if let Some(&index) = self.by_name.get(name) {
            if !scan.deps.contains(&index) {
                scan.deps.push(index);
            }
            if !scan.deferred_deps.contains(&index) {
                scan.deferred_deps.push(index);
            }
            return true;
        }
        if skip_if_initializing == Some(name) {
            // The statement names the importer's own module (`from . import
            // name`): the lowerer resolves it through the self-package path.
            return true;
        }
        if self.stack.iter().any(|(_, frame)| frame.as_str() == name) {
            // The target is initializing right now (an ancestor package or a
            // module that closes an import cycle): it cannot become a
            // dependency edge, so leave the statement deferred. The lowerer
            // then binds a runtime import stub, which resolves the module value
            // once initialization finished — exactly CPython's partially
            // initialized module.
            return false;
        }
        // A site-packages module is preloaded only when its body is
        // declaration-only, exactly like a nested absolute import. An
        // executable body stays a deferred runtime stub; compiling it would
        // run its module-level work while this unit initializes.
        let site_module = resolve_module(&module_search_roots(importer_dir, root), name)
            .and_then(|chain| chain.into_iter().last())
            .is_some_and(|module| !module.namespace && is_site_package_path(&module.path));
        if site_module && !self.preloadable_nested_module(name, importer_dir, root) {
            return false;
        }
        // A bundled module whose initializer can raise keeps its lazy import
        // semantics: linking it would run that guard at program startup, long
        // before the code that actually needs the module.
        if self.bundled_module_raises_at_import(name, importer_dir, root) {
            return false;
        }
        let units_before = self.units.len();
        let diags_before = self.diags.len();
        let loaded_before: Vec<PathBuf> = self.loaded.keys().cloned().collect();
        let names_before: Vec<String> = self.by_name.keys().cloned().collect();
        let namespaces_before = self.namespaces.clone();
        let failed_before = self.failed.clone();
        let loaded = self.load_named(name, importer_dir, root);
        let succeeded = matches!(&loaded, NamedLoad::Loaded(_) | NamedLoad::InProgress)
            && self.diags.len() == diags_before;
        if !succeeded {
            self.diags.truncate(diags_before);
            self.units.truncate(units_before);
            self.loaded.retain(|path, _| loaded_before.contains(path));
            self.by_name.retain(|name, _| names_before.contains(name));
            self.namespaces = namespaces_before;
            self.failed = failed_before;
            return false;
        }
        if let NamedLoad::Loaded(loaded) = loaded {
            for index in loaded {
                if !scan.deps.contains(&index) {
                    scan.deps.push(index);
                }
                // A nested relative import only runs when its enclosing
                // function does, so the edge is soft: the initializer order
                // may relax it to break a cycle. A freshly loaded target must
                // be classified like one that was already present.
                if !scan.deferred_deps.contains(&index) {
                    scan.deferred_deps.push(index);
                }
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_imports(
        &mut self,
        module: &ast::ModModule,
        source: &str,
        display: &Path,
        importer_dir: &Path,
        root: &Path,
        current: &str,
        package: &str,
        scan: &mut ImportScan,
    ) {
        scan.lazy_nested = current == "__main__" && lower::dispatches_from_sys_argv(&module.body);
        self.scan_stmts(
            &module.body,
            source,
            display,
            importer_dir,
            root,
            current,
            package,
            scan,
            false,
            false,
            false,
        );
    }

    /// Visits every import in `stmts`.
    ///
    /// `deferred == false` is the module body: its imports are resolved and
    /// linked eagerly, so their initializers keep dependency order
    /// (dependencies before importers) and circular imports are diagnosed.
    /// `deferred == true` means the import runs only when the enclosing
    /// function or class body executes, so it is recorded as a
    /// `(module, member)` edge and never loaded. This keeps optional
    /// dependency graphs (for example `rich/_extension.py` importing
    /// `rich.pretty` and `rich.traceback` inside a function) out of the
    /// program unless their code is actually needed. A bundled
    /// standard-library source is the exception: Hydro ships it, so it is
    /// compiled eagerly (see [`Self::link_bundled_stdlib_import`]). So is a
    /// *relative* nested import, which can only name a module of the importing
    /// package: it is linked eagerly too (see
    /// [`Self::link_nested_relative_import`]).
    ///
    /// Module-level control flow (`if`/`for`/`while`/`with` in the module body)
    /// is *conditional*: its body runs while the module initializes, so an
    /// import there may not be dropped — NumPy imports `_core` inside an
    /// `if`/`else`. A module found on the search path is linked like a
    /// top-level import, while one that is absent stays deferred (a platform
    /// branch that does not run on this host must still compile).
    ///
    /// Branches whose guard is fixed by the import contract are still skipped
    /// — `if TYPE_CHECKING:` never runs (annotations are not evaluated) and
    /// `if __name__ == "__main__":` is false for an imported module — so
    /// type-only and demo imports are not even recorded.
    ///
    /// `optional` marks the body of a module-level `try`: imports there are
    /// linked when they resolve (so the binding is a normal module reference)
    /// and otherwise recorded as deferred, leaving the runtime
    /// `ModuleNotFoundError` for the handler. Nested functions, classes and
    /// handler bodies are never optional.
    #[allow(clippy::too_many_arguments)]
    fn scan_stmts(
        &mut self,
        stmts: &[ast::Stmt],
        source: &str,
        display: &Path,
        importer_dir: &Path,
        root: &Path,
        current: &str,
        package: &str,
        scan: &mut ImportScan,
        deferred: bool,
        optional: bool,
        conditional: bool,
    ) {
        // Imports inside a function or class body execute only when the
        // enclosing code runs, never while the module initializes. A target
        // they link is therefore *not* an initialization-order dependency:
        // marking it soft keeps the topological pass free to move it after the
        // importer, breaking the cycles that arise when two same-package
        // modules lazily import each other (`multiprocessing.util` ->
        // `forkserver` -> `util`). A module-level `try` body is scanned with
        // `deferred` too but does run at import time, so `optional` keeps it
        // hard.
        let lazy = deferred && !optional;
        // Two kinds of module keep some function-local imports deferred:
        // `test.support` (imported by every test child, but most helpers name
        // optional stdlib packages and other support modules only inside
        // rarely-used functions) and a command-line script that dispatches on
        // `sys.argv`, where a given run reaches only one branch. Native modules
        // still resolve through the builtin table.
        let lazy_support = deferred && lazy_stdlib_nested_unit(current);
        let lazy_script = deferred && scan.lazy_nested;
        let deps_before = scan.deps.len();
        for stmt in stmts {
            match stmt {
                ast::Stmt::Import(s) => {
                    for alias in &s.names {
                        if deferred {
                            if (lazy_script
                                || (lazy_support && test_support_lazy_target(alias.name.as_str())))
                                && !native_provides_child(alias.name.as_str())
                                && hydro_ir::stdlib::module(alias.name.as_str()).is_none()
                            {
                                scan.record_deferred(alias.name.as_str(), None);
                                continue;
                            }
                            // Native modules bind without loading anything.
                            // Preload an existing user module quietly so the
                            // lowerer can link it; an optional module that
                            // fails to resolve stays deferred.
                            if native_provides_child(alias.name.as_str()) {
                                // The native parent builds this child on
                                // demand; there is no compilable unit.
                                scan.record_deferred(alias.name.as_str(), None);
                                continue;
                            }
                            if !native_without_source(alias.name.as_str()) {
                                if optional {
                                    if !self.optional_import(
                                        alias.name.as_str(),
                                        importer_dir,
                                        root,
                                        scan,
                                    ) {
                                        scan.record_deferred(alias.name.as_str(), None);
                                    }
                                } else if !self.link_bundled_stdlib_import(
                                    alias.name.as_str(),
                                    importer_dir,
                                    root,
                                    scan,
                                ) {
                                    // Preload an existing user module quietly
                                    // so the lowerer can link it; a module
                                    // that fails to resolve stays deferred.
                                    if self.import_free_module(
                                        alias.name.as_str(),
                                        importer_dir,
                                        root,
                                    ) {
                                        if let Some(index) = self.probe_named(
                                            alias.name.as_str(),
                                            importer_dir,
                                            root,
                                        ) {
                                            if !scan.deps.contains(&index) {
                                                scan.deps.push(index);
                                            }
                                        }
                                    }
                                    scan.record_deferred(alias.name.as_str(), None);
                                }
                            }
                            continue;
                        }
                        self.resolve_import(
                            source,
                            display,
                            package,
                            importer_dir,
                            root,
                            alias.name.as_str(),
                            alias.range,
                            scan,
                            conditional,
                        );
                    }
                }
                ast::Stmt::ImportFrom(s) => {
                    let level = s.level.as_ref().map(|level| level.to_u32()).unwrap_or(0);
                    let module_name = match lower::resolve_import_name(
                        level,
                        s.module.as_ref().map(|module| module.as_str()),
                        package,
                    ) {
                        Ok(name) => name,
                        Err(message) => {
                            self.push_span(source, display, s.range, codes::UNSUPPORTED, message);
                            scan.failed = true;
                            continue;
                        }
                    };
                    if (lazy_script || (lazy_support && test_support_lazy_target(&module_name)))
                        && hydro_ir::stdlib::module(&module_name).is_none()
                    {
                        for alias in &s.names {
                            if alias.name.as_str() == "*" {
                                scan.record_deferred(&module_name, None);
                                continue;
                            }
                            scan.record_deferred(&format!("{module_name}.{}", alias.name), None);
                        }
                        scan.record_deferred(&module_name, None);
                        continue;
                    }
                    if hydro_ir::stdlib::module(&module_name).is_some() {
                        // `from unittest import mock`: `mock` is not a native
                        // table entry but a vendored pure-Python submodule of
                        // a native package. Link every such unit so the
                        // module value exists in `sys.modules` before the
                        // binding is read. A plain member of a native module
                        // is a spec constant/function and needs no unit.
                        //
                        // A nested import (inside a function or class body)
                        // runs only when that code does, so its vendored
                        // submodule is a *soft* dependency: linking it hard
                        // would make the initializer order treat a lazy edge
                        // as a module-level cycle. `multiprocessing.util`
                        // imports `forkserver` from a function, and a hard
                        // edge there forces `connection` before `context`,
                        // the opposite of what `connection`'s module-level
                        // `from .context import reduction` needs. Record the
                        // edge in `deferred_deps` instead; the unit is still
                        // linked, but the ordering pass may place it after
                        // the importer.
                        if deferred {
                            let mut target = if source_backed_native_submodule(&module_name) {
                                let mut target = vec![module_name.clone()];
                                target.extend(vendored_native_member(&module_name, &s.names));
                                target
                            } else {
                                vendored_native_member(&module_name, &s.names)
                            };
                            target.dedup();
                            for full in target {
                                let deps_before = scan.deps.len();
                                self.resolve_import(
                                    source,
                                    display,
                                    package,
                                    importer_dir,
                                    root,
                                    &full,
                                    s.range,
                                    scan,
                                    conditional,
                                );
                                // The statement runs only when the enclosing
                                // function does, so its initializer need not
                                // precede the importer. Keep the unit linked
                                // (visible to the lowerer) but record the edge
                                // as a nested dependency so the ordering pass
                                // may relax it: a hard edge would otherwise
                                // make a lazy import look like a module-level
                                // cycle (see `multiprocessing.util` ->
                                // `forkserver` -> `connection` -> `context`).
                                for &index in &scan.deps[deps_before..] {
                                    if !scan.deferred_deps.contains(&index) {
                                        scan.deferred_deps.push(index);
                                    }
                                }
                            }
                            continue;
                        }
                        if source_backed_native_submodule(&module_name) {
                            // The spec is only interface metadata; the
                            // implementation is the vendored source, so link
                            // the module itself and any vendored child
                            // submodule named by this import.
                            let mut fulls = vec![module_name.clone()];
                            fulls.extend(vendored_native_member(&module_name, &s.names));
                            for full in fulls {
                                self.resolve_import(
                                    source,
                                    display,
                                    package,
                                    importer_dir,
                                    root,
                                    &full,
                                    s.range,
                                    scan,
                                    conditional,
                                );
                            }
                        } else {
                            for full in vendored_native_member(&module_name, &s.names) {
                                self.resolve_import(
                                    source,
                                    display,
                                    package,
                                    importer_dir,
                                    root,
                                    &full,
                                    s.range,
                                    scan,
                                    conditional,
                                );
                            }
                        }
                        continue;
                    }
                    if deferred {
                        if optional {
                            // A module-level `try` body runs in normal
                            // execution order, so a submodule that resolves can
                            // be linked like an eager import. A submodule that
                            // is absent (or cannot be compiled) stays deferred
                            // and raises `ModuleNotFoundError` at runtime, which
                            // the surrounding `except ImportError` handles.
                            for alias in &s.names {
                                if alias.name.as_str() == "*" {
                                    // A wildcard import needs the module's
                                    // exports. A package that compiles is
                                    // linked like an eager import, so the
                                    // lowerer can bind its public names; an
                                    // absent or unloadable one stays deferred
                                    // and reports its runtime import error.
                                    // `from . import *` names this package
                                    // itself, which the lowerer expands from
                                    // the unit's own signatures.
                                    if module_name != current
                                        && self.optional_import(
                                            &module_name,
                                            importer_dir,
                                            root,
                                            scan,
                                        )
                                    {
                                        if !scan.star_imports.contains(&module_name) {
                                            scan.star_imports.push(module_name.clone());
                                        }
                                    } else {
                                        scan.record_deferred(&module_name, None);
                                    }
                                    continue;
                                }
                                let full = format!("{module_name}.{}", alias.name);
                                if self.optional_import(&full, importer_dir, root, scan) {
                                    continue;
                                }
                                // `from pkg import name` may bind an attribute
                                // of `pkg`; linking the base module lets the
                                // lowerer resolve exports. If the name is not
                                // an export, the deferred edge below keeps the
                                // runtime import error.
                                self.optional_import(&module_name, importer_dir, root, scan);
                                scan.record_deferred(&module_name, Some(alias.name.as_str()));
                            }
                            continue;
                        }
                        // A function-local *relative* import names a module in
                        // the importer's own package tree, which the compiler
                        // ships with the program: link it like a module-level
                        // import so the binding is static when the function
                        // runs (`from .thread import ThreadPoolExecutor` in
                        // `concurrent.futures.__getattr__`, `from .sub import
                        // Sub` in a package hook). A target that cannot be
                        // loaded here keeps the deferred runtime stub below,
                        // so an unreachable body never fails compilation.
                        if s.level.as_ref().map(|level| level.to_u32()).unwrap_or(0) > 0
                            && self.link_nested_relative_import(
                                &module_name,
                                s,
                                importer_dir,
                                root,
                                scan,
                                current,
                            )
                        {
                            continue;
                        }
                        // A bundled stdlib source named only from this nested
                        // block (`from copy import copy`) is compiled like a
                        // module-level import; third-party and project targets
                        // keep the deferred pass below.
                        let _ =
                            self.link_bundled_stdlib_import(&module_name, importer_dir, root, scan);
                        if self.import_free_module(&module_name, importer_dir, root) {
                            if let Some(index) = self.probe_named(&module_name, importer_dir, root)
                            {
                                if !scan.deps.contains(&index) {
                                    scan.deps.push(index);
                                }
                            }
                        }
                        for alias in &s.names {
                            if alias.name.as_str() != "*" {
                                let full = format!("{module_name}.{}", alias.name);
                                // `from pkg import sub` names a submodule
                                // before it names a package attribute; a
                                // bundled stdlib submodule is linked the same
                                // way as the base module.
                                if self.link_bundled_stdlib_import(&full, importer_dir, root, scan)
                                {
                                    continue;
                                }
                                if self.import_free_module(&full, importer_dir, root) {
                                    if let Some(index) = self.probe_named(&full, importer_dir, root)
                                    {
                                        if !scan.deps.contains(&index) {
                                            scan.deps.push(index);
                                        }
                                    }
                                }
                                // `from pkg import sub` names the submodule
                                // `pkg.sub` whenever it exists on the search
                                // path, exactly like CPython's import
                                // machinery. Record it separately so the
                                // deferred-site preload targets the module
                                // itself instead of the package attribute:
                                // Hydro compiles everything ahead of time, so
                                // an unlinked submodule would otherwise turn
                                // the call site into a `ModuleNotFoundError`.
                                if self.by_name.contains_key(&full)
                                    || resolve_module(
                                        &module_search_roots(importer_dir, root),
                                        &full,
                                    )
                                    .is_some()
                                {
                                    scan.record_deferred(&full, None);
                                }
                                scan.record_deferred(&module_name, Some(alias.name.as_str()));
                            }
                        }
                        continue;
                    }
                    // `from . import name` inside the package's own
                    // `__init__.py` names this very module; importing it again
                    // would look like a cycle.
                    // A relative import that names an ancestor package
                    // (`from . import types` inside `pkg/core.py`) targets the
                    // package that is initializing right now. CPython exposes
                    // the partially initialized package and binds the named
                    // submodule, so no dependency edge on the ancestor may be
                    // added: it would turn the ancestor/submodule relation into
                    // a spurious cycle and reorder the initializers.
                    let ancestor_initializing = module_name != current
                        && current
                            .strip_prefix(module_name.as_str())
                            .is_some_and(|rest| rest.starts_with('.'))
                        && self
                            .stack
                            .iter()
                            .any(|(_, frame)| frame.as_str() == module_name.as_str());
                    // Only a pure submodule import may drop the ancestor edge:
                    // `from . import types` binds `pkg.types` (linked on its
                    // own), while `from . import name` reading a package
                    // attribute (`def greeting`) needs the package's late
                    // global table.
                    let all_submodules = ancestor_initializing
                        && !s.names.is_empty()
                        && s.names.iter().all(|alias| {
                            alias.name.as_str() != "*" && {
                                let full = format!("{module_name}.{}", alias.name);
                                self.by_name.contains_key(&full)
                                    || resolve_module(
                                        &module_search_roots(importer_dir, root),
                                        &full,
                                    )
                                    .is_some()
                            }
                        });
                    let ancestor_package = all_submodules;
                    let mut deferred_base = false;
                    if module_name != current && !ancestor_package {
                        deferred_base = self.resolve_import(
                            source,
                            display,
                            package,
                            importer_dir,
                            root,
                            &module_name,
                            s.range,
                            scan,
                            conditional,
                        );
                    }
                    // `from pkg import sub` may name a submodule rather than
                    // an attribute; load it when it exists. A submodule that is
                    // initializing right now stays a submodule binding (see
                    // [`Self::probe_submodule`]), never a package attribute.
                    for alias in &s.names {
                        if alias.name.as_str() == "*" {
                            continue;
                        }
                        let full = format!("{module_name}.{}", alias.name);
                        if !deferred_base {
                            if let Some(index) = self.probe_submodule_conditional(
                                &full,
                                importer_dir,
                                root,
                                scan,
                                conditional,
                            ) {
                                if !scan.deps.contains(&index) {
                                    scan.deps.push(index);
                                }
                                continue;
                            }
                        }
                        // The base module is installed at runtime by a
                        // meta-path finder: bind the member through the
                        // deferred import stub, which imports the base and
                        // reads its attribute when the statement executes.
                        if deferred_base && module_name != current {
                            scan.record_deferred(&module_name, Some(alias.name.as_str()));
                            continue;
                        }
                        // The branch may not run: a member the linked module
                        // does not export must stay a runtime `ImportError`
                        // instead of rejecting the whole program.
                        if conditional && module_name != current {
                            scan.record_conditional_member(&module_name, alias.name.as_str());
                        }
                        // Inside module-level control flow an absent module
                        // may simply be a branch that does not run here.
                        // Record the real base module and member so the
                        // lowerer binds `from base import member` late
                        // instead of rejecting the program: the runtime
                        // imports the base (executing it in its own namespace)
                        // and then reads the attribute. Recording the
                        // synthetic `base.member` module path instead would
                        // make the runtime look for an unrelated submodule
                        // and fail with "`base` is not a package".
                        //
                        // The package's own `from . import name` is the
                        // exception: the lowerer gates that binding on the
                        // dotted submodule record, so keep it to preserve the
                        // late-bound (runtime) behavior for a name this
                        // `__init__.py` may only define conditionally.
                        if conditional
                            && (module_name == current || !self.by_name.contains_key(&module_name))
                        {
                            if module_name == current {
                                scan.record_deferred(&full, None);
                            } else {
                                scan.record_deferred(&module_name, Some(alias.name.as_str()));
                            }
                        }
                    }
                    if module_name != current
                        && !deferred_base
                        && s.names.iter().any(|alias| alias.name.as_str() == "*")
                    {
                        scan.star_imports.push(module_name.clone());
                    }
                }
                ast::Stmt::FunctionDef(s) => self.scan_stmts(
                    &s.body,
                    source,
                    display,
                    importer_dir,
                    root,
                    current,
                    package,
                    scan,
                    true,
                    false,
                    false,
                ),
                ast::Stmt::AsyncFunctionDef(s) => self.scan_stmts(
                    &s.body,
                    source,
                    display,
                    importer_dir,
                    root,
                    current,
                    package,
                    scan,
                    true,
                    false,
                    false,
                ),
                // A class body executes when the class statement runs. At
                // module level that is during module initialization, so its
                // imports are ordinary dependencies ordered like every other
                // module-level import (CPython's `email.message` imports
                // `email.iterators` from its `Message` class body). A class
                // inside a deferred function keeps its imports deferred. The
                // conditional flag keeps a module that is absent on this
                // platform a runtime error instead of a compile diagnostic,
                // matching the previous deferred behaviour for such branches.
                ast::Stmt::ClassDef(s) => self.scan_stmts(
                    &s.body,
                    source,
                    display,
                    importer_dir,
                    root,
                    current,
                    package,
                    scan,
                    deferred,
                    false,
                    conditional || !deferred,
                ),
                ast::Stmt::If(s) => {
                    // Module-level branches execute while the module
                    // initializes, so imports inside them are linked (or
                    // recorded as deferred when the module is absent — a
                    // platform branch that does not run here). Inside a
                    // function or class body the whole block stays deferred.
                    let conditional = conditional || !deferred;
                    let branch = lower::static_if_branch(&s.test, current);
                    if branch != Some(false) {
                        self.scan_stmts(
                            &s.body,
                            source,
                            display,
                            importer_dir,
                            root,
                            current,
                            package,
                            scan,
                            deferred,
                            optional,
                            conditional,
                        );
                    }
                    if branch != Some(true) {
                        self.scan_stmts(
                            &s.orelse,
                            source,
                            display,
                            importer_dir,
                            root,
                            current,
                            package,
                            scan,
                            deferred,
                            optional,
                            conditional,
                        );
                    }
                }
                ast::Stmt::For(s) => {
                    self.scan_loop_body(
                        &s.body,
                        &s.orelse,
                        source,
                        display,
                        importer_dir,
                        root,
                        current,
                        package,
                        scan,
                        deferred,
                        optional,
                        conditional,
                    );
                }
                ast::Stmt::AsyncFor(s) => {
                    self.scan_loop_body(
                        &s.body,
                        &s.orelse,
                        source,
                        display,
                        importer_dir,
                        root,
                        current,
                        package,
                        scan,
                        deferred,
                        optional,
                        conditional,
                    );
                }
                ast::Stmt::While(s) => {
                    self.scan_loop_body(
                        &s.body,
                        &s.orelse,
                        source,
                        display,
                        importer_dir,
                        root,
                        current,
                        package,
                        scan,
                        deferred,
                        optional,
                        conditional,
                    );
                }
                ast::Stmt::Try(s) => {
                    // The body of a module-level `try` runs in normal
                    // execution order: imports that resolve can be linked
                    // eagerly, while missing ones stay deferred so the handler
                    // catches the runtime `ModuleNotFoundError`.
                    self.scan_stmts(
                        &s.body,
                        source,
                        display,
                        importer_dir,
                        root,
                        current,
                        package,
                        scan,
                        true,
                        optional || !deferred,
                        conditional,
                    );
                    // Handler, `else` and `finally` bodies execute at import
                    // time too (a handler only on an exception), so their
                    // imports are conditional rather than dropped. Nested in a
                    // function they stay deferred like every other block.
                    let conditional = conditional || !deferred;
                    for handler in &s.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        self.scan_stmts(
                            &handler.body,
                            source,
                            display,
                            importer_dir,
                            root,
                            current,
                            package,
                            scan,
                            deferred,
                            false,
                            conditional,
                        );
                    }
                    self.scan_stmts(
                        &s.orelse,
                        source,
                        display,
                        importer_dir,
                        root,
                        current,
                        package,
                        scan,
                        deferred,
                        false,
                        conditional,
                    );
                    self.scan_stmts(
                        &s.finalbody,
                        source,
                        display,
                        importer_dir,
                        root,
                        current,
                        package,
                        scan,
                        deferred,
                        false,
                        conditional,
                    );
                }
                ast::Stmt::With(s) => self.scan_stmts(
                    &s.body,
                    source,
                    display,
                    importer_dir,
                    root,
                    current,
                    package,
                    scan,
                    deferred,
                    optional,
                    conditional || !deferred,
                ),
                ast::Stmt::AsyncWith(s) => self.scan_stmts(
                    &s.body,
                    source,
                    display,
                    importer_dir,
                    root,
                    current,
                    package,
                    scan,
                    deferred,
                    optional,
                    conditional || !deferred,
                ),
                _ => {}
            }
        }
        if lazy {
            let new_deps: Vec<usize> = scan.deps[deps_before..].to_vec();
            for index in new_deps {
                if !scan.deferred_deps.contains(&index) {
                    scan.deferred_deps.push(index);
                }
            }
        }
    }

    /// Scans a loop body and its `else` clause (imports may appear in either).
    #[allow(clippy::too_many_arguments)]
    fn scan_loop_body(
        &mut self,
        body: &[ast::Stmt],
        orelse: &[ast::Stmt],
        source: &str,
        display: &Path,
        importer_dir: &Path,
        root: &Path,
        current: &str,
        package: &str,
        scan: &mut ImportScan,
        deferred: bool,
        optional: bool,
        conditional: bool,
    ) {
        self.scan_stmts(
            body,
            source,
            display,
            importer_dir,
            root,
            current,
            package,
            scan,
            deferred,
            optional,
            conditional || !deferred,
        );
        self.scan_stmts(
            orelse,
            source,
            display,
            importer_dir,
            root,
            current,
            package,
            scan,
            deferred,
            optional,
            conditional || !deferred,
        );
    }

    /// Resolves one module-level user import and loads it on demand.
    ///
    /// A module that is still initializing (an ancestor package of the
    /// importer) is recorded for late binding.
    ///
    /// `conditional` marks an import that runs only when a module-level
    /// control-flow branch executes (`if`/loop/`with`, or a `try` handler).
    /// The loader still links the module when the search path finds it — NumPy
    /// imports its `_core` package inside `if __NUMPY_SETUP__: ... else:` — but
    /// an absent module stays deferred instead of failing compilation: a
    /// platform branch that never runs must not require the platform's
    /// modules, and the runtime raises `ModuleNotFoundError` only if the branch
    /// actually executes.
    #[allow(clippy::too_many_arguments)]
    fn resolve_import(
        &mut self,
        source: &str,
        display: &Path,
        package: &str,
        importer_dir: &Path,
        module_root: &Path,
        name: &str,
        range: rustpython_parser::text_size::TextRange,
        scan: &mut ImportScan,
        conditional: bool,
    ) -> bool {
        if native_without_source(name) {
            return false;
        }
        if native_provides_child(name) && !conditional {
            // The native parent builds this child on demand, so there is no
            // vendored unit to compile. Bind through the runtime module table
            // when the statement actually runs.
            scan.record_deferred(name, None);
            return true;
        }
        if name == "__main__" {
            // The entry module is never loaded as a dependency: the runtime
            // publishes its module value under the canonical name, and the
            // lowerer binds `import __main__` / `from __main__ import x`
            // against the entry global namespace.
            return false;
        }

        // A compiled extension is resolved by the lowerer: it binds
        // aliases/members to `Callee::Extension` and needs no linked module
        // unit. Look it up before rejecting dotted names so `pkg.sub_ext`
        // works without package Python code. A relative import inside a
        // subpackage spells the extension as an absolute dotted name, so a
        // source-relative miss is retried from the package root (`pkg/sub.py`
        // importing `.sub_ext` searches `<root>/pkg/sub_ext`, not
        // `<root>/pkg/pkg/sub_ext`), exactly like `Lowerer::find_extension`.
        // Without the retry the scan reports `module '...' not found` for an
        // extension the lowerer would have bound.
        let extension = match lower::find_extension_for_source(display, name) {
            lower::ExtensionLookup::Missing => {
                lower::extension_lookup_from_package(display, package, name)
            }
            found => found,
        };
        match extension {
            lower::ExtensionLookup::Found { path, .. } => {
                // The extension's initializer can import Python modules that
                // no source statement names; remember it so the loader can
                // link those support modules (see
                // `preload_extension_support_modules`).
                scan.record_extension(name, &path.to_string_lossy());
                return false;
            }
            lower::ExtensionLookup::Incompatible { path, reason } => {
                self.push_span(
                    source,
                    display,
                    range,
                    codes::UNSUPPORTED,
                    format!(
                        "compiled extension '{}' is incompatible: {reason}",
                        path.display()
                    ),
                );
                scan.failed = true;
                return false;
            }
            lower::ExtensionLookup::Ambiguous { paths } => {
                self.push_span(
                    source,
                    display,
                    range,
                    codes::UNSUPPORTED,
                    lower::ambiguous_artifacts_message(&paths),
                );
                scan.failed = true;
                return false;
            }
            lower::ExtensionLookup::PackageInit { path, reason } => {
                self.push_span(
                    source,
                    display,
                    range,
                    codes::UNSUPPORTED,
                    lower::package_init_artifact_message(&path, &reason),
                );
                scan.failed = true;
                return false;
            }
            lower::ExtensionLookup::Missing => {}
        }

        let units_before = self.units.len();
        let diags_before = self.diags.len();
        let loaded_before: Vec<PathBuf> = self.loaded.keys().cloned().collect();
        let names_before: Vec<String> = self.by_name.keys().cloned().collect();
        let namespaces_before = self.namespaces.clone();
        let failed_before = self.failed.clone();
        match self.load_named(name, importer_dir, module_root) {
            NamedLoad::Loaded(loaded) => {
                for index in loaded {
                    if !scan.deps.contains(&index) {
                        scan.deps.push(index);
                    }
                }
                false
            }
            NamedLoad::Failed => {
                if conditional {
                    // A branch that may not run must not reject the program:
                    // roll the failed load back and defer the import to the
                    // runtime stub, which only the executing branch reaches.
                    self.diags.truncate(diags_before);
                    self.units.truncate(units_before);
                    self.loaded.retain(|path, _| loaded_before.contains(path));
                    self.by_name
                        .retain(|existing, _| names_before.contains(existing));
                    self.namespaces = namespaces_before;
                    self.failed = failed_before;
                    scan.record_deferred(name, None);
                    return true;
                }
                scan.failed = true;
                false
            }
            // The module is initializing right now: an ancestor package, or a
            // module reached through a true import cycle. No second unit is
            // created; members are read late from its global table once the
            // outer frame finishes its one-time initializer.
            NamedLoad::InProgress => {
                scan.record_late(name);
                false
            }
            NamedLoad::Missing => {
                if conditional || runtime_dynamic_submodule(name, importer_dir, module_root) {
                    // The branch may not run on this platform/interpreter, or
                    // a meta-path finder installs the module at runtime
                    // (`six.moves`): link nothing and let the runtime importer
                    // resolve it when the statement executes.
                    scan.record_deferred(name, None);
                    return true;
                }
                self.push_span(
                    source,
                    display,
                    range,
                    codes::UNSUPPORTED,
                    format!("module '{name}' not found: not supported on the import search path"),
                );
                if let Some(last) = self.diags.last_mut() {
                    last.help =
                        Some("expected a module file on the import search path".to_string());
                }
                scan.failed = true;
                false
            }
        }
    }

    fn push_span(
        &mut self,
        source: &str,
        display: &Path,
        range: rustpython_parser::text_size::TextRange,
        code: &'static str,
        message: impl Into<String>,
    ) {
        let start = u32::from(range.start()) as usize;
        let (line, col) = diag::line_col(source, start);
        let end_col = col + u32::from(range.len()).max(1);
        self.diags.push(
            Diagnostic::new(&display.to_string_lossy(), line, col, message)
                .with_code(code)
                .with_span(end_col),
        );
    }
}

/// Whether `name` resolves to a compiled extension visible from `source`.
///
/// Both the source-relative and the package-root lookups are consulted: a
/// relative import inside a package names an absolute dotted module, which is
/// rooted at the directory containing the package rather than at the source
/// file's own directory.
fn extension_referenced(source: &Path, package: &str, name: &str) -> bool {
    !matches!(
        lower::find_extension_for_source(source, name),
        lower::ExtensionLookup::Missing
    ) || !matches!(
        lower::extension_lookup_from_package(source, package, name),
        lower::ExtensionLookup::Missing
    )
}

/// Whether every import reachable at import time in `stmts` can be linked by
/// the frontend: no compiled extension and no star import.
///
/// Function bodies do not run while the module initializes, so their imports
/// are not inspected; class bodies do run, and control-flow bodies may run, so
/// both are descended into. Together with [`import_time_raise`], this is the
/// gate for linking a module named by a module-level `try: import ...`: the
/// statement executes on every run, so its target must not need the runtime
/// extension loader and must not refuse to import under some platform.
fn optional_target_linkable(path: &Path, package: &str, stmts: &[ast::Stmt]) -> bool {
    stmts.iter().all(|stmt| match stmt {
        ast::Stmt::Import(s) => s.names.iter().all(|alias| {
            let imported = alias.name.as_str();
            hydro_ir::stdlib::module(imported).is_some()
                || !extension_referenced(path, package, imported)
        }),
        ast::Stmt::ImportFrom(s) => {
            let level = s.level.as_ref().map(|level| level.to_u32()).unwrap_or(0);
            let Ok(module_name) = lower::resolve_import_name(
                level,
                s.module.as_ref().map(|module| module.as_str()),
                package,
            ) else {
                return false;
            };
            if hydro_ir::stdlib::module(&module_name).is_some() {
                return true;
            }
            if extension_referenced(path, package, &module_name) {
                return false;
            }
            s.names.iter().all(|alias| {
                let name = alias.name.as_str();
                name != "*"
                    && !extension_referenced(path, package, &format!("{module_name}.{name}"))
            })
        }
        // Definitions only bind names; a class body, however, executes.
        ast::Stmt::FunctionDef(_) | ast::Stmt::AsyncFunctionDef(_) => true,
        ast::Stmt::ClassDef(s) => optional_target_linkable(path, package, &s.body),
        ast::Stmt::If(s) => {
            optional_target_linkable(path, package, &s.body)
                && optional_target_linkable(path, package, &s.orelse)
        }
        ast::Stmt::For(s) => {
            optional_target_linkable(path, package, &s.body)
                && optional_target_linkable(path, package, &s.orelse)
        }
        ast::Stmt::AsyncFor(s) => {
            optional_target_linkable(path, package, &s.body)
                && optional_target_linkable(path, package, &s.orelse)
        }
        ast::Stmt::While(s) => {
            optional_target_linkable(path, package, &s.body)
                && optional_target_linkable(path, package, &s.orelse)
        }
        ast::Stmt::With(s) => optional_target_linkable(path, package, &s.body),
        ast::Stmt::AsyncWith(s) => optional_target_linkable(path, package, &s.body),
        ast::Stmt::Try(s) => {
            optional_target_linkable(path, package, &s.body)
                && optional_target_linkable(path, package, &s.orelse)
                && optional_target_linkable(path, package, &s.finalbody)
                && s.handlers.iter().all(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    optional_target_linkable(path, package, &handler.body)
                })
        }
        _ => true,
    })
}

/// Whether `path` lives inside a configured third-party site tree.
///
/// The pinned ecosystem tree is often named `site` (`HYDRO_SITE_PACKAGES` may
/// point at any directory name), and venv layouts differ, so the check follows
/// the configured roots instead of matching the literal `site-packages`/
/// `dist-packages` directory names. `PYTHONPATH` entries are not site roots:
/// those trees keep their eager import order.
///
/// Both sides are compared after canonicalization, so a symlinked site tree
/// resolves exactly like the importer resolves it.
fn is_site_package_path(path: &Path) -> bool {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if canonical.components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some("site-packages") | Some("dist-packages")
        )
    }) {
        return true;
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(list) = std::env::var_os("HYDRO_SITE_PACKAGES") {
        roots.extend(std::env::split_paths(&list));
    }
    for prefix in [
        std::env::var_os("VIRTUAL_ENV").map(PathBuf::from),
        std::env::var_os("CONDA_PREFIX").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        roots.extend(lower::prefix_site_packages(&prefix));
    }
    roots.iter().any(|root| {
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        canonical.starts_with(&root)
    })
}

/// Whether `path` lives in the vendored standard-library tree.
///
/// Bundled stdlib sources are compiled like project sources, so a module
/// referenced only from a nested block can be linked eagerly instead of
/// falling back to a runtime import stub (Hydro has no runtime source
/// compiler). Third-party site trees are covered by
/// [`is_site_package_path`]; this check admits the standard library the
/// compiler ships with.
fn is_bundled_stdlib_path(path: &Path) -> bool {
    let Some(root) = bundled_stdlib_root() else {
        return false;
    };
    let root = fs::canonicalize(&root).unwrap_or(root);
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical.starts_with(root)
}

/// First dotted component of a module name (`test.support` -> `test`).
fn top_package(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

/// Whether nested imports of this unit stay deferred instead of being
/// preloaded into the program.
///
/// `test.support` is imported by every official test child and `pdb` is
/// pulled in by `doctest` just to redirect debugger output; both name heavy
/// optional dependencies only inside rarely-used functions. Their nested
/// imports resolve through the runtime compiler when one of those functions
/// actually runs.
fn lazy_stdlib_nested_unit(name: &str) -> bool {
    name.starts_with("test.support") || name == "pdb"
}

/// Whether a nested import inside `test.support` should stay deferred.
///
/// Only `test` and `test.support` itself stay linked (the package and module
/// are already part of the program). Every helper module and optional stdlib
/// package is reached only by a rarely-used function; `force_color()` keeps its
/// environment save/restore inline so importing `test.support` does not pull
/// `os_helper` and its dependency tree.
fn test_support_lazy_target(name: &str) -> bool {
    if matches!(name, "test" | "test.support") {
        return false;
    }
    top_package(name) != "test" || name.starts_with("test.support")
}

/// Directories searched for user modules, in order: the importing file's
/// directory, the root of the current package chain (so `pkg.a` can import
/// `pkg.b`), `HYDRO_SITE_PACKAGES`, the site-packages directories of
/// `VIRTUAL_ENV`/`CONDA_PREFIX`, `PYTHONPATH`, and the vendored `stdlib/py`
/// tree shipped with Hydro ([`bundled_stdlib_root`]).
///
/// Project modules, site-packages and `PYTHONPATH` entries precede the vendored
/// standard library. `HYDRO_STDLIB` (a CPython `Lib` directory) is ignored; it
/// was removed with the CPython-free runtime. `HYDRO_STDLIB_DIR` selects an
/// alternate vendored root instead (see [`bundled_stdlib_root`]).
/// The nearest `.venv` directory at or above `start` that holds a
/// `site-packages` tree.
fn nearest_project_venv(start: &Path) -> Option<PathBuf> {
    let start = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    start.ancestors().map(|dir| dir.join(".venv")).find(|venv| {
        venv.join("pyvenv.cfg").is_file() && !lower::prefix_site_packages(venv).is_empty()
    })
}

fn module_search_roots(importer_dir: &Path, module_root: &Path) -> Vec<PathBuf> {
    let hydro_site_packages = std::env::var_os("HYDRO_SITE_PACKAGES");
    let pythonpath = std::env::var_os("PYTHONPATH");
    // An activated environment wins; otherwise the project's own `.venv`
    // (what `uv sync`/`uv venv` create) is found the way `tea find` finds it.
    let virtual_env = std::env::var_os("VIRTUAL_ENV")
        .map(PathBuf::from)
        .or_else(|| nearest_project_venv(importer_dir));
    let conda_prefix = std::env::var_os("CONDA_PREFIX").map(PathBuf::from);
    let bundled_stdlib = bundled_stdlib_root();
    module_search_roots_from(
        importer_dir,
        module_root,
        hydro_site_packages.as_deref(),
        pythonpath.as_deref(),
        virtual_env.as_deref(),
        conda_prefix.as_deref(),
        bundled_stdlib.as_deref(),
    )
}

/// Directory of the pure-Python standard library modules vendored with Hydro
/// (`stdlib/py` in the repository).
///
/// An explicit `HYDRO_STDLIB_DIR` overrides the search when it names an
/// existing directory; it is checked on every call so tests and embedders can
/// switch roots without restarting the process. Otherwise the first existing
/// candidate is cached for the process, in order: `<exe dir>/stdlib/py`,
/// `<exe dir>/../stdlib/py`, `<exe dir>/../share/hydro/stdlib/py`, then the
/// checkout derived from the crate's compile-time location
/// (`CARGO_MANIFEST_DIR/../../stdlib/py`, canonicalized). Executable-relative
/// candidates come first so a shipped tree is never shadowed by the checkout of
/// the machine that built it. `None` when no candidate exists.
fn bundled_stdlib_root() -> Option<PathBuf> {
    static ROOT: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| {
        let mut candidates = Vec::new();
        if let Some(exe_dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
        {
            candidates.push(exe_dir.join("stdlib").join("py"));
            candidates.push(exe_dir.join("..").join("stdlib").join("py"));
            candidates.push(
                exe_dir
                    .join("..")
                    .join("share")
                    .join("hydro")
                    .join("stdlib")
                    .join("py"),
            );
        }
        candidates.push(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("stdlib")
                .join("py"),
        );
        candidates
            .into_iter()
            .find(|dir| dir.is_dir())
            .and_then(|dir| fs::canonicalize(dir).ok())
    });
    if let Some(dir) = std::env::var_os("HYDRO_STDLIB_DIR") {
        let dir = PathBuf::from(dir);
        if dir.is_dir() {
            return Some(fs::canonicalize(&dir).unwrap_or(dir));
        }
    }
    ROOT.clone()
}

/// Whether `name` resolves to a module from the vendored standard library.
///
/// Such a module ships with Hydro, so an import of it is available in the same
/// way as a native spec, whether its implementation is native or pure Python.
fn resolves_to_bundled_stdlib(name: &str, root: &Path) -> bool {
    resolve_module(&module_search_roots(root, root), name).is_some_and(|chain| {
        chain
            .last()
            .is_some_and(|module| is_bundled_stdlib_path(&module.path))
    })
}

/// Whether `path` lives in a tree whose modules the deferred preload may link:
/// a third-party site tree or the vendored standard library.
///
/// Both ship modules the program does not own, and Hydro has no runtime
/// compiler to load them on demand, so a nested import of one of them must be
/// compiled into the program. Project modules are deliberately excluded: they
/// keep the lazy semantics of conditional module-level imports.
fn is_preloadable_module_path(path: &Path) -> bool {
    is_site_package_path(path) || is_bundled_stdlib_path(path) || is_pythonpath_path(path)
}

/// Whether `path` lives under a `PYTHONPATH` search root.
///
/// `PYTHONPATH` is an explicit, user-supplied import root: its modules are
/// linked eagerly for a module-level import, so a nested import of the same
/// tree must be linkable too (the official test harness puts its `test.*`
/// helpers on `PYTHONPATH`). A symlinked helper tree is matched both before
/// and after canonicalization.
fn is_pythonpath_path(path: &Path) -> bool {
    let Some(list) = std::env::var_os("PYTHONPATH") else {
        return false;
    };
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    std::env::split_paths(&list).any(|root| {
        if path.starts_with(&root) {
            return true;
        }
        let root = fs::canonicalize(&root).unwrap_or(root);
        canonical.starts_with(root)
    })
}

/// Builds the module search path from raw environment values.
///
/// Order: the importing directory and the current package root, then
/// `HYDRO_SITE_PACKAGES`, the site-packages directories of `VIRTUAL_ENV` and
/// `CONDA_PREFIX`, `PYTHONPATH`, and the vendored `stdlib/py` tree
/// ([`bundled_stdlib_root`]). Every user location therefore takes precedence
/// over the standard library.
///
/// Missing and non-directory entries are dropped and duplicates are searched
/// only once (compared after canonicalization).
fn module_search_roots_from(
    importer_dir: &Path,
    module_root: &Path,
    hydro_site_packages: Option<&std::ffi::OsStr>,
    pythonpath: Option<&std::ffi::OsStr>,
    virtual_env: Option<&Path>,
    conda_prefix: Option<&Path>,
    bundled_stdlib: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = vec![importer_dir.to_path_buf(), module_root.to_path_buf()];
    for list in [hydro_site_packages].into_iter().flatten() {
        dirs.extend(std::env::split_paths(list));
    }
    for prefix in [virtual_env, conda_prefix].into_iter().flatten() {
        dirs.extend(lower::prefix_site_packages(prefix));
    }
    for list in [pythonpath].into_iter().flatten() {
        dirs.extend(std::env::split_paths(list));
    }
    dirs.extend(bundled_stdlib.map(Path::to_path_buf));

    let mut seen = HashSet::new();
    dirs.retain(|dir| {
        if !dir.is_dir() {
            return false;
        }
        let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        seen.insert(key)
    });
    dirs
}

/// Whether one module-level statement only declares names or data.
///
/// Imports, definitions, assignments, docstrings and statically dead guards
/// carry no control flow of their own, so an eager preload can run them early.
/// Assignments are admitted generically — helper modules routinely bind caches
/// and constants at module scope (`pydantic.plugin._loader` is the motivating
/// example), and module-level `try` imports already link the same shape. The
/// preload paths separately require every imported module to resolve and roll
/// the load back on any diagnostic. Statements that run control flow of their
/// own (`for`, `while`, `with`, `try`) and non-docstring expression statements
/// stay deferred: they may perform observable work or depend on state the
/// early initializer cannot see.
fn declaration_only_stmt(stmt: &ast::Stmt, name: &str) -> bool {
    match stmt {
        ast::Stmt::Import(_) | ast::Stmt::ImportFrom(_) => true,
        ast::Stmt::FunctionDef(_)
        | ast::Stmt::AsyncFunctionDef(_)
        | ast::Stmt::ClassDef(_)
        | ast::Stmt::Assign(_)
        | ast::Stmt::AnnAssign(_)
        | ast::Stmt::AugAssign(_)
        | ast::Stmt::Pass(_) => true,
        // `del name` only edits this module's own namespace (`copy.py` drops
        // its temporary dispatch alias this way), so an eager preload cannot
        // observe it from outside.
        ast::Stmt::Delete(_) => true,
        // Only a docstring is a side-effect-free expression.
        ast::Stmt::Expr(s) => matches!(
            &*s.value,
            ast::Expr::Constant(constant) if matches!(constant.value, ast::Constant::Str(_))
        ),
        // A statically dead branch never runs at import time; a taken one may
        // contain control flow the preload must not move earlier.
        ast::Stmt::If(s) => lower::static_if_branch(&s.test, name) == Some(false),
        _ => false,
    }
}

/// Whether executing `stmts` during module initialization can raise.
///
/// A nested import is normally linked eagerly, which runs the target's body at
/// program startup. That is only safe when the body cannot refuse to import:
/// `multiprocessing.popen_forkserver` raises `ImportError` when the platform
/// cannot pass descriptors over a socket, and CPython only imports it on
/// demand. A module with an initialization-time `raise` must keep its lazy
/// semantics, so the nested import stays deferred instead of failing the
/// program before the code that needs it runs.
fn import_time_raise(stmts: &[ast::Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        ast::Stmt::Raise(_) => true,
        ast::Stmt::If(s) => import_time_raise(&s.body) || import_time_raise(&s.orelse),
        ast::Stmt::For(s) => import_time_raise(&s.body) || import_time_raise(&s.orelse),
        ast::Stmt::AsyncFor(s) => import_time_raise(&s.body) || import_time_raise(&s.orelse),
        ast::Stmt::While(s) => import_time_raise(&s.body) || import_time_raise(&s.orelse),
        ast::Stmt::With(s) => import_time_raise(&s.body),
        ast::Stmt::AsyncWith(s) => import_time_raise(&s.body),
        // A class body executes while the module initializes; its methods do
        // not.
        ast::Stmt::ClassDef(s) => import_time_raise(&s.body),
        // `try` bodies and handlers are deliberately not descended into: a
        // raise there may be caught, or only run when another import failed.
        _ => false,
    })
}

/// Whether one module-level statement of a deferred-preload candidate only
/// declares names or data.
///
/// Like [`declaration_only_stmt`], with statically resolved branches entered:
/// a *taken* branch runs at import time, so its body must satisfy the same
/// rule, and the dead `else` is skipped. `pydantic/deprecated/parse.py` only
/// binds a warning alias under `if not TYPE_CHECKING:`, and that shape must
/// stay linkable. A dynamic branch may run, so it remains ineligible. The
/// optional-import path keeps [`declaration_only_stmt`] because it additionally
/// inspects imports inside taken branches for extension loaders.
fn preloadable_body_stmt(stmt: &ast::Stmt, name: &str) -> bool {
    match stmt {
        ast::Stmt::If(s) => {
            // `if not TYPE_CHECKING:` is taken at runtime even though the
            // compiler keeps the branch dynamic; `parse.py` binds its warning
            // alias there.
            if lower::negated_type_checking(&s.test) {
                return s.body.iter().all(|stmt| preloadable_body_stmt(stmt, name));
            }
            match lower::static_if_branch(&s.test, name) {
                Some(true) => s.body.iter().all(|stmt| preloadable_body_stmt(stmt, name)),
                Some(false) => s
                    .orelse
                    .iter()
                    .all(|stmt| preloadable_body_stmt(stmt, name)),
                None => false,
            }
        }
        other => declaration_only_stmt(other, name),
    }
}

/// Pure-Python submodules of *native* packages that Hydro vendors with a
/// non-flat path in its own `stdlib/py` tree.
///
/// `unittest` is implemented natively: it has no package directory and no
/// `__path__`, so `unittest.mock` cannot be found by the ordinary
/// `root/unittest/mock.py` lookup through the native parent, yet the vendored
/// tree ships `unittest/mock.py`. The map is deliberately closed — only names
/// Hydro actually vendors are listed — so an unrelated `pkg.sub` import keeps
/// failing instead of silently borrowing an unrelated file. The returned
/// package is the import package the compiled unit records (`unittest`), which
/// is also what makes `unittest.mock` a submodule attribute of the native
/// parent at run time.
fn vendored_native_submodule(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "unittest.mock" => Some(("unittest/mock.py", "unittest")),
        // The native `html` module covers `escape`/`unescape`; the parser and
        // the HTML5 entity table are the vendored pure-Python children.
        "html.entities" => Some(("html/entities.py", "html")),
        "html.parser" => Some(("html/parser.py", "html")),
        _ => None,
    }
}

/// Whether a stdlib module with a native spec is actually backed by a vendored
/// pure-Python implementation that must be compiled and linked.
///
/// `html.parser` and `html.entities` keep a spec for their interface metadata,
/// but the native `html` module only implements `escape`/`unescape`; the
/// parser and the HTML5 entity table are the vendored children. Treating the
/// spec as a native stub would leave the imported module empty, so the loader
/// has to serve these from their source instead of short-circuiting.
pub(crate) fn source_backed_native_submodule(name: &str) -> bool {
    vendored_native_submodule(name).is_some()
        || vendored_native_source(name).is_some()
        // The asyncio package's submodules are vendored CPython source even
        // though their central specs exist; the package itself is mapped in
        // `vendored_native_source_file`, so the normal package-chain resolver
        // loads the parent first and gives each child its `asyncio` package.
        || matches!(
            name,
            "asyncio.coroutines"
                | "asyncio.events"
                | "asyncio.staggered"
                | "unittest.result"
                | "unittest.util"
        )
}

/// Whether `name` is served by a native spec with no vendored source
/// implementation.
///
/// Such a module binds through the runtime's native table and needs no
/// compiled unit; a source-backed spec (see
/// [`source_backed_native_submodule`]) must still be linked.
fn native_without_source(name: &str) -> bool {
    hydro_ir::stdlib::module(name).is_some() && !source_backed_native_submodule(name)
}

/// The vendored native-package submodules named by
/// `from <module> import ...`.
///
/// A native package's spec describes only its flat surface, but Hydro may
/// also vendor pure-Python submodules next to it (`multiprocessing.context`,
/// `unittest.mock`). Every alias that names such a vendored child is linked,
/// so its compiled unit exists in `sys.modules` before the binding is read.
/// The same applies to a source-backed native submodule such as
/// `http.cookies`: it is linked only when its vendored source actually
/// exists, so a tree without the file keeps the declaration-only fallback
/// instead of failing to compile.
fn vendored_native_member(module: &str, names: &[ast::Alias]) -> Vec<String> {
    names
        .iter()
        .filter_map(|alias| {
            if alias.name.as_str() == "*" {
                return None;
            }
            let full = format!("{module}.{}", alias.name);
            if native_provides_child(&full) {
                // The native parent already answers this child (for example
                // `ctypes.wintypes`); linking the vendored file would compile
                // a package initializer whose platform-only imports do not
                // exist here.
                return None;
            }
            if vendored_native_submodule(&full).is_some()
                || vendored_native_source(&full).is_some()
                || vendored_native_child_exists(&full)
            {
                Some(full)
            } else {
                None
            }
        })
        .collect()
}

/// Nested submodules the native runtime exposes through a parent attribute.
///
/// The central spec table only names top-level modules, so the loader would
/// otherwise fall back to the vendored `pkg/child.py` and compile the package
/// initializer. `ctypes.wintypes` is the platform example: the native
/// `ctypes` module builds it on demand, and the vendored source is only the
/// Windows spelling.
fn native_provides_child(name: &str) -> bool {
    matches!(name, "ctypes.wintypes")
}

/// Whether the vendored `stdlib/py` tree ships a source file for `name`.
///
/// This is the general form of the closed [`vendored_native_submodule`] map:
/// a native package that also vendors a package directory
/// (`stdlib/py/multiprocessing/`) can name its children with ordinary
/// relative imports (`from . import context`), and those children are
/// loadable modules like any other vendored source. Only the bundled tree
/// participates, so a site-packages or `PYTHONPATH` entry never turns a
/// native member into a borrowed source module.
fn vendored_native_child_exists(name: &str) -> bool {
    let Some(root) = bundled_stdlib_root() else {
        return false;
    };
    let relative = name.replace('.', "/");
    root.join(format!("{relative}.py")).is_file()
        || root.join(&relative).join("__init__.py").is_file()
}

/// Pure-Python submodules of *native* packages whose implementation is a
/// vendored source file rather than a flat module.
///
/// `http` is the native HTTP server package: it has no Python package
/// directory and no `__path__`, so `http.cookies` cannot be found by the
/// ordinary `root/http/cookies.py` chain (that chain would also load
/// `http/__init__.py` and replace the native parent). The child is resolved
/// directly from the vendored `stdlib/py` tree and compiled with `http` as its
/// import package, exactly like [`vendored_native_submodule`]. The map is
/// deliberately closed: only modules Hydro vendors are listed, so an unrelated
/// `pkg.sub` keeps failing instead of borrowing a file.
fn vendored_native_source_file(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "http.cookies" => Some(("http/cookies.py", "http")),
        "http.cookiejar" => Some(("http/cookiejar.py", "http")),
        // The native `http.server` only covers the pydoc serving surface; the
        // full request-handler/server classes are the vendored source.
        "http.server" => Some(("http/server.py", "http")),
        // `statistics` and `decimal` keep their native spec for the runtime
        // ABI, but the vendored CPython 3.14 source is the implementation:
        // it covers the full public surface the module programs exercise.
        "statistics" => Some(("statistics.py", "")),
        "decimal" => Some(("decimal.py", "")),
        // The native `fractions`, `pathlib` and `pickle` surfaces are partial;
        // the full CPython 3.14 sources are the implementation the module
        // programs exercise (exact `Fraction`/`Path` behaviour and the binary
        // pickle protocol).
        "fractions" => Some(("fractions.py", "")),
        "pathlib" => Some(("pathlib/__init__.py", "pathlib")),
        "pickle" => Some(("pickle.py", "")),
        // The native `html` module only covers `escape`/`unescape`; the full
        // CPython source also loads the HTML5 entity table at import time, so
        // the vendored implementation is the complete one.
        "html" => Some(("html/__init__.py", "html")),
        // The native `gzip` module only covers the decompression helpers;
        // `GzipFile` and the text/iterator surface are the vendored source.
        "gzip" => Some(("gzip.py", "")),
        // `asyncio` is CPython's complete pure-Python package over the
        // coroutine fiber protocol; the native spec only provides the
        // low-level hooks and is shadowed by the vendored package.
        "asyncio" => Some(("asyncio/__init__.py", "asyncio")),
        // `selectors` and `unittest` are complete pure-Python packages whose
        // full CPython surfaces (BaseSelector/SelectorKey, the
        // IsolatedAsyncioTestCase async runner and friends) need the vendored
        // source rather than the partial native spec.
        "selectors" => Some(("selectors.py", "")),
        "unittest" => Some(("unittest/__init__.py", "unittest")),
        _ => None,
    }
}

/// The source file of a [`vendored_native_source_file`], resolved in the
/// vendored `stdlib/py` tree.
///
/// Only the vendored root participates, so a site-packages or `PYTHONPATH`
/// entry never satisfies a module whose implementation is the standard
/// library's. `None` when the file is not vendored, which leaves the name to
/// its native spec (if any) instead of turning the import into a hard compile
/// error.
fn vendored_native_source(name: &str) -> Option<ResolvedModule> {
    let (relative, package) = vendored_native_source_file(name)?;
    let root = bundled_stdlib_root()?;
    let path = root.join(relative);
    if path.is_file() {
        Some(ResolvedModule {
            path,
            name: name.to_string(),
            package: package.to_string(),
            root,
            namespace: false,
        })
    } else {
        None
    }
}

/// Resolves `name` on the module search path.
///
/// Returns the package ancestors and the module itself in order, so the loader
/// can initialize parents first. Namespace packages (directories without
/// `__init__.py`) are valid package segments: a real module or package found
/// later on the search path wins over a namespace portion, matching CPython's
/// `PathFinder`.
fn resolve_module(roots: &[PathBuf], name: &str) -> Option<Vec<ResolvedModule>> {
    if name.is_empty() || name.split('.').any(|part| part.is_empty()) {
        return None;
    }
    // A source-backed submodule of a native package (`http.cookies`) has no
    // parent directory on the search path; resolve the child directly from the
    // vendored standard-library tree and keep the native parent as its package.
    if let Some(resolved) = vendored_native_source(name) {
        return Some(vec![resolved]);
    }
    // A vendored submodule of a native package has no parent directory on the
    // search path; resolve it directly from the bundled `stdlib/py` tree.
    if let Some((file, package)) = vendored_native_submodule(name) {
        if let Some(root) = bundled_stdlib_root() {
            let path = root.join(file);
            if path.is_file() {
                return Some(vec![ResolvedModule {
                    path,
                    name: name.to_string(),
                    package: package.to_string(),
                    root,
                    namespace: false,
                }]);
            }
        }
    }
    let parts: Vec<&str> = name.split('.').collect();
    let mut namespace = None;
    for root in roots {
        if let Some(mut chain) = resolve_module_in(root, &parts) {
            for module in &mut chain {
                module.root = root.clone();
            }
            if chain.last().is_some_and(|module| module.namespace) {
                // Keep looking for a real package/module in a later root.
                namespace.get_or_insert(chain);
            } else {
                return Some(chain);
            }
        }
    }
    namespace
}

/// Whether a missing dotted module may be installed at runtime by a
/// `sys.meta_path` finder.
///
/// `six.moves` is the canonical case: `six.py` registers a finder that serves
/// the whole `six.moves` tree out of an in-memory table, so no module file
/// exists for the static loader to link. Such a name is deferred to the
/// runtime importer, which walks the live `sys.meta_path`.
fn runtime_dynamic_submodule(name: &str, importer_dir: &Path, module_root: &Path) -> bool {
    let Some((parent, _)) = name.rsplit_once('.') else {
        return false;
    };
    if parent.is_empty() {
        return false;
    }
    let roots = module_search_roots(importer_dir, module_root);
    resolve_module(&roots, parent).is_some()
}

fn resolve_module_in(root: &Path, parts: &[&str]) -> Option<Vec<ResolvedModule>> {
    let mut dir = root.to_path_buf();
    let mut chain = Vec::with_capacity(parts.len());
    let mut name = String::new();
    for (index, part) in parts.iter().enumerate() {
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(part);
        let last = index + 1 == parts.len();
        let package_dir = dir.join(part);
        // `.hy` modules exist only inside Hydro Semantics projects.
        let hydro_dir = source_ext::is_hydro_root(root);
        let init_hy = package_dir.join("__init__.hy");
        let module_hy = dir.join(format!("{part}.hy"));
        let init = if hydro_dir && init_hy.is_file() {
            init_hy
        } else {
            package_dir.join("__init__.py")
        };
        let module_file = if hydro_dir && module_hy.is_file() {
            module_hy
        } else {
            dir.join(format!("{part}.py"))
        };
        if last {
            if init.is_file() {
                chain.push(ResolvedModule {
                    path: init,
                    name: name.clone(),
                    package: name,
                    root: PathBuf::new(),
                    namespace: false,
                });
                return Some(chain);
            }
            if module_file.is_file() {
                let package = match name.rsplit_once('.') {
                    Some((parent, _)) => parent.to_string(),
                    None => String::new(),
                };
                chain.push(ResolvedModule {
                    path: module_file,
                    name,
                    package,
                    root: PathBuf::new(),
                    namespace: false,
                });
                return Some(chain);
            }
            if package_dir.is_dir() {
                // A namespace package: the directory is importable but has no
                // `__init__.py` and therefore no module body.
                chain.push(ResolvedModule {
                    path: package_dir,
                    name: name.clone(),
                    package: name,
                    root: PathBuf::new(),
                    namespace: true,
                });
                return Some(chain);
            }
            return None;
        }
        if init.is_file() {
            chain.push(ResolvedModule {
                path: init,
                name: name.clone(),
                package: name.clone(),
                root: PathBuf::new(),
                namespace: false,
            });
            dir = package_dir;
            continue;
        }
        // A plain module cannot contain submodules: `pkg.sub` is unresolved
        // even when `pkg.py` exists.
        if module_file.is_file() {
            return None;
        }
        if !package_dir.is_dir() {
            return None;
        }
        // Intermediate namespace segment: continue the dotted chain inside
        // the directory.
        chain.push(ResolvedModule {
            path: package_dir.clone(),
            name: name.clone(),
            package: name.clone(),
            root: PathBuf::new(),
            namespace: true,
        });
        dir = package_dir;
    }
    None
}

/// Absolute module names a top-level package spells out for dynamic dispatch.
///
/// pydantic 2.x exposes its public API through PEP 562 `__getattr__` and a
/// `_dynamic_imports` table whose values are relative module names
/// (`'.main'`, `'.type_adapter'`, `'.deprecated.tools'`): the table is read at
/// attribute-access time and `importlib.import_module` runs then, so no
/// `import` statement names those modules and the loader would never compile
/// them. This is the bounded static half of that pattern — module discovery for
/// the AOT compiler, not runtime compilation:
///
/// * only a **top-level package initializer** is scanned: `pkg/__init__.py`
///   whose package has no dot. Its table is the package's public API surface.
///   A nested package (`numpy/_typing/__init__.py`, `pkg/sub/__init__.py`) or a
///   plain module keeps its table lazy: CPython reaches those tables only after
///   the enclosing package graph finished initializing, and eagerly compiling
///   the targets would run internal annotation helpers before the parent
///   publishes its re-exports (NumPy's `_typing._dtype_like` reads
///   `numpy.dtype`, which `numpy._core` installs only when its own body runs);
/// * only string constants that are elements or values of a `dict`, `list`,
///   `tuple` or `set` display, or arguments of a call, are considered. A
///   docstring, a bare `X = '.name'` assignment and every other string stay
///   ordinary data;
/// * the constant must be relative and name a real module: it is resolved
///   against the unit's `__package__` exactly like a relative import (`pkg` for
///   `pkg/__init__.py`), so absolute external names (`'pydantic_core'`),
///   sentinel spellings (`'__module__'`) and literals with no file on the
///   search path are dropped. A resolved target may itself be nested
///   (`'.deprecated.tools'` -> `pkg.deprecated.tools`); the restriction is on
///   the *naming* unit, not on the target;
/// * the scan stops at function and class bodies: a literal there runs only
///   when that code does, so it stays as lazy as a nested import;
/// * a name already provided by a static import or by the native module table
///   is dropped, so a module keeps one unit and one initializer.
///
/// Returns absolute names (`pkg.main`) in discovery order.
fn dynamic_import_candidates(module: &ast::ModModule, current: &str, package: &str) -> Vec<String> {
    // A top-level package initializer is the dynamic-dispatch surface
    // preloaded from *relative* literals. Everything else (entry script,
    // conftest, REPL fragment, nested package, plain module) still imports
    // standard-library modules by name at runtime, so an absolute literal that
    // names a stdlib source module is preloaded as well; its lazy neighbour
    // semantics are unaffected because the stdlib graph never depends on the
    // importing script.
    let package_initializer = !package.is_empty() && !package.contains('.') && package == current;
    let mut literals: Vec<String> = Vec::new();
    collect_dynamic_dispatch_stmts(&module.body, current, &mut literals);
    let mut candidates: Vec<String> = Vec::new();
    for literal in literals {
        let name = if package_initializer {
            resolve_dynamic_module_literal(&literal, package)
        } else {
            is_dotted_identifier(&literal)
                .then(|| literal.clone())
                .filter(|name| stdlib_source_module(name))
        };
        let Some(name) = name else {
            continue;
        };
        if name == current
            || hydro_ir::stdlib::module(&name).is_some()
            || candidates.contains(&name)
        {
            continue;
        }
        candidates.push(name);
    }
    candidates
}

/// Whether `name` is a dotted identifier (`pkg`, `pkg.mod`).
fn is_dotted_identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c == '_' || c.is_alphanumeric()))
}

/// Whether `text` is an identifier or a dotted name.
fn is_dotted_name(text: &str) -> bool {
    text.split('.').all(|part| {
        !part.is_empty()
            && !part.starts_with(|c: char| c.is_ascii_digit())
            && part.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

/// Whether the module at `source` binds one of `strings` at its top level,
/// leaving out the module's own name, private names and single letters.
fn defines_any(source: &Path, module: &str, strings: &HashSet<&str>) -> bool {
    let Ok(text) = fs::read_to_string(source) else {
        return false;
    };
    let Ok(ast::Mod::Module(tree)) =
        rustpython_parser::parse(&text, Mode::Module, &source.to_string_lossy())
    else {
        return false;
    };
    tree.body.iter().any(|stmt| {
        let name = match stmt {
            ast::Stmt::ClassDef(class) => class.name.as_str(),
            ast::Stmt::FunctionDef(function) => function.name.as_str(),
            ast::Stmt::Assign(assign) => match assign.targets.first() {
                Some(ast::Expr::Name(target)) => target.id.as_str(),
                _ => return false,
            },
            _ => return false,
        };
        name != module && name.len() > 1 && !name.starts_with('_') && strings.contains(name)
    })
}

/// Whether `name` resolves to a Python source module in the vendored standard
/// library (`stdlib/py`).
///
/// Used to decide whether an absolute dynamic-import literal may be loaded on
/// demand. User modules and site-packages keep their lazy semantics.
fn stdlib_source_module(name: &str) -> bool {
    let Some(root) = bundled_stdlib_root() else {
        return false;
    };
    resolve_module(&[root], name).is_some()
}

/// Resolves one relative dispatch literal against the naming unit's package.
///
/// Returns `None` for an absolute name, a literal that is only dots (the
/// package itself), a malformed relative import, or a name that is not a valid
/// dotted identifier. The caller decides whether the module exists.
fn resolve_dynamic_module_literal(literal: &str, package: &str) -> Option<String> {
    if package.is_empty() {
        return None;
    }
    let dots = literal.bytes().take_while(|byte| *byte == b'.').count();
    if dots == 0 || dots == literal.len() {
        return None;
    }
    let level = u32::try_from(dots).ok()?;
    let name = lower::resolve_import_name(level, Some(&literal[dots..]), package).ok()?;
    if !is_dotted_identifier(&name) {
        return None;
    }
    Some(name)
}

/// Collects dispatch literals from the module-level statements of a unit.
///
/// Module-level control flow executes while the module initialises, so a
/// dispatch table inside it counts; function and class bodies run later and are
/// not entered. `current` makes the same statically fixed branches as the
/// import scan (`if TYPE_CHECKING:` never runs, `if __name__ == "__main__":`
/// is false for an imported module).
fn collect_dynamic_dispatch_stmts(stmts: &[ast::Stmt], current: &str, out: &mut Vec<String>) {
    for stmt in stmts {
        match stmt {
            ast::Stmt::Assign(s) => collect_dynamic_dispatch_expr(&s.value, out),
            ast::Stmt::AnnAssign(s) => {
                if let Some(value) = &s.value {
                    collect_dynamic_dispatch_expr(value, out);
                }
            }
            ast::Stmt::AugAssign(s) => collect_dynamic_dispatch_expr(&s.value, out),
            ast::Stmt::Expr(s) => collect_dynamic_dispatch_expr(&s.value, out),
            ast::Stmt::If(s) => {
                let branch = lower::static_if_branch(&s.test, current);
                if branch != Some(false) {
                    collect_dynamic_dispatch_stmts(&s.body, current, out);
                }
                if branch != Some(true) {
                    collect_dynamic_dispatch_stmts(&s.orelse, current, out);
                }
            }
            ast::Stmt::For(s) => {
                collect_dynamic_dispatch_stmts(&s.body, current, out);
                collect_dynamic_dispatch_stmts(&s.orelse, current, out);
            }
            ast::Stmt::AsyncFor(s) => {
                collect_dynamic_dispatch_stmts(&s.body, current, out);
                collect_dynamic_dispatch_stmts(&s.orelse, current, out);
            }
            ast::Stmt::While(s) => {
                collect_dynamic_dispatch_stmts(&s.body, current, out);
                collect_dynamic_dispatch_stmts(&s.orelse, current, out);
            }
            ast::Stmt::With(s) => collect_dynamic_dispatch_stmts(&s.body, current, out),
            ast::Stmt::AsyncWith(s) => collect_dynamic_dispatch_stmts(&s.body, current, out),
            ast::Stmt::Match(s) => {
                for case in &s.cases {
                    collect_dynamic_dispatch_stmts(&case.body, current, out);
                }
            }
            ast::Stmt::Try(s) => {
                collect_dynamic_dispatch_stmts(&s.body, current, out);
                for handler in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_dynamic_dispatch_stmts(&handler.body, current, out);
                }
                collect_dynamic_dispatch_stmts(&s.orelse, current, out);
                collect_dynamic_dispatch_stmts(&s.finalbody, current, out);
            }
            ast::Stmt::TryStar(s) => {
                collect_dynamic_dispatch_stmts(&s.body, current, out);
                for handler in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_dynamic_dispatch_stmts(&handler.body, current, out);
                }
                collect_dynamic_dispatch_stmts(&s.orelse, current, out);
                collect_dynamic_dispatch_stmts(&s.finalbody, current, out);
            }
            // Function and class bodies run later: their literals stay lazy,
            // like nested imports. Imports and the remaining statements carry
            // no dispatch table.
            _ => {}
        }
    }
}

/// Collects dispatch literals from one module-level expression.
///
/// Only container displays and call arguments carry module names; a bare string
/// expression (a docstring) or an unrelated constant is never inspected.
fn collect_dynamic_dispatch_expr(expr: &ast::Expr, out: &mut Vec<String>) {
    // A string expression statement is a docstring, not a dispatch table.
    if matches!(expr, ast::Expr::Constant(_)) {
        return;
    }
    collect_nested_dispatch_literals(expr, out);
}

/// Walks one dispatch container or call and records every relative string.
///
/// Dict keys are attribute names (`'Thing'`), so only values name modules. A
/// nested container stays inside the dispatch context; anything else (a name,
/// an f-string, an operation) is dynamic and cannot be resolved statically.
fn collect_nested_dispatch_literals(expr: &ast::Expr, out: &mut Vec<String>) {
    match expr {
        ast::Expr::Dict(dict) => {
            for value in &dict.values {
                collect_nested_dispatch_literals(value, out);
            }
        }
        ast::Expr::List(list) => {
            for element in &list.elts {
                collect_nested_dispatch_literals(element, out);
            }
        }
        ast::Expr::Tuple(tuple) => {
            for element in &tuple.elts {
                collect_nested_dispatch_literals(element, out);
            }
        }
        ast::Expr::Set(set) => {
            for element in &set.elts {
                collect_nested_dispatch_literals(element, out);
            }
        }
        ast::Expr::Call(call) => {
            // `__import__("mod")` / `importlib.import_module("mod")` name their
            // module explicitly. Unlike an arbitrary string argument, such a
            // literal is an import request, so an absolute name is recorded and
            // the caller decides whether it names a vendored stdlib module.
            let callee = match call.func.as_ref() {
                ast::Expr::Name(name) => Some(name.id.as_str()),
                ast::Expr::Attribute(attribute) => Some(attribute.attr.as_str()),
                _ => None,
            };
            if matches!(callee, Some("__import__" | "import_module")) {
                if let Some(ast::Expr::Constant(constant)) = call.args.first() {
                    if let ast::Constant::Str(value) = &constant.value {
                        out.push(value.clone());
                    }
                }
            }
            for argument in &call.args {
                collect_nested_dispatch_literals(argument, out);
            }
            for keyword in &call.keywords {
                collect_nested_dispatch_literals(&keyword.value, out);
            }
        }
        ast::Expr::Constant(constant) => {
            if let ast::Constant::Str(value) = &constant.value {
                if value.starts_with('.') {
                    out.push(value.clone());
                }
            }
        }
        _ => {}
    }
}

/// Effective `__all__` of a loaded unit, including names a module re-exports
/// through module-level `from dependency import *`.
///
/// NumPy builds its public surface with `from .umath import *` followed by
/// `extend_all(umath)`, which appends the dependency's `__all__` to its own at
/// runtime. A star import of that module must therefore see the union, not the
/// literal list only; otherwise whole dependency surfaces (`absolute`, every
/// ufunc, ...) silently disappear from `numpy._core` and `numpy`.
///
/// A dependency without a literal `__all__` contributes its public export
/// names (the same fallback CPython uses). `visiting` breaks cycles: a module
/// reached again keeps its literal list.
fn effective_module_all(
    units: &[LoadedModule],
    exports: &[HashMap<String, lower::UserExport>],
    index: usize,
    visiting: &mut HashSet<usize>,
) -> Option<Vec<String>> {
    let literal = lower::module_all_names(&units[index].module.body);
    if !visiting.insert(index) {
        return literal;
    }
    let Some(mut names) = literal else {
        visiting.remove(&index);
        return None;
    };
    for dependency in &units[index].star_imports {
        let Some(dep) = units
            .iter()
            .position(|unit| unit.name.as_str() == dependency.as_str())
        else {
            continue;
        };
        let extra = match effective_module_all(units, exports, dep, visiting) {
            Some(dep_names) => dep_names,
            None => {
                let mut public: Vec<String> = exports[dep]
                    .keys()
                    .filter(|name| !name.starts_with('_'))
                    .cloned()
                    .collect();
                public.sort();
                public
            }
        };
        for name in extra {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    visiting.remove(&index);
    Some(names)
}

/// One module-level import of a unit, in the form the initializer-order pass
/// needs: a whole module (a module alias) or named members.
enum ModuleImportKind {
    /// `import a.b` / `from x import sub`: binding the module value does not
    /// need the target's body to have run.
    ModuleAlias,
    /// `from a import name, other`: named members, some of which are direct
    /// function handles.
    Members(Vec<String>),
}

/// Collects the imports that execute while a unit's module body initializes.
///
/// Nested function and class bodies run later and carry no ordering
/// requirement; module-level control flow does execute, so its imports count.
/// Branches whose guard is statically fixed are resolved like the import scan
/// (`if TYPE_CHECKING:` never runs).
fn collect_initializer_imports(
    stmts: &[ast::Stmt],
    current: &str,
    package: &str,
    out: &mut Vec<(String, ModuleImportKind)>,
) {
    for stmt in stmts {
        match stmt {
            ast::Stmt::Import(s) => {
                for alias in &s.names {
                    out.push((alias.name.to_string(), ModuleImportKind::ModuleAlias));
                }
            }
            ast::Stmt::ImportFrom(s) => {
                let level = s.level.as_ref().map(|level| level.to_u32()).unwrap_or(0);
                let Ok(module) = lower::resolve_import_name(
                    level,
                    s.module.as_ref().map(|module| module.as_str()),
                    package,
                ) else {
                    continue;
                };
                out.push((
                    module,
                    ModuleImportKind::Members(
                        s.names.iter().map(|alias| alias.name.to_string()).collect(),
                    ),
                ));
            }
            // Definitions only execute their own nested imports when called.
            ast::Stmt::FunctionDef(_) | ast::Stmt::AsyncFunctionDef(_) | ast::Stmt::ClassDef(_) => {
            }
            ast::Stmt::If(s) => {
                let branch = lower::static_if_branch(&s.test, current);
                if branch != Some(false) {
                    collect_initializer_imports(&s.body, current, package, out);
                }
                if branch != Some(true) {
                    collect_initializer_imports(&s.orelse, current, package, out);
                }
            }
            ast::Stmt::For(s) => {
                collect_initializer_imports(&s.body, current, package, out);
                collect_initializer_imports(&s.orelse, current, package, out);
            }
            ast::Stmt::AsyncFor(s) => {
                collect_initializer_imports(&s.body, current, package, out);
                collect_initializer_imports(&s.orelse, current, package, out);
            }
            ast::Stmt::While(s) => {
                collect_initializer_imports(&s.body, current, package, out);
                collect_initializer_imports(&s.orelse, current, package, out);
            }
            ast::Stmt::With(s) => collect_initializer_imports(&s.body, current, package, out),
            ast::Stmt::AsyncWith(s) => collect_initializer_imports(&s.body, current, package, out),
            ast::Stmt::Match(s) => {
                for case in &s.cases {
                    collect_initializer_imports(&case.body, current, package, out);
                }
            }
            ast::Stmt::Try(s) => {
                collect_initializer_imports(&s.body, current, package, out);
                for handler in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_initializer_imports(&handler.body, current, package, out);
                }
                collect_initializer_imports(&s.orelse, current, package, out);
                collect_initializer_imports(&s.finalbody, current, package, out);
            }
            ast::Stmt::TryStar(s) => {
                collect_initializer_imports(&s.body, current, package, out);
                for handler in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_initializer_imports(&handler.body, current, package, out);
                }
                collect_initializer_imports(&s.orelse, current, package, out);
                collect_initializer_imports(&s.finalbody, current, package, out);
            }
            _ => {}
        }
    }
}

/// Names a module body binds to a compiled function handle.
///
/// Such exports exist as callable handles before the defining module's body
/// runs; importing one does not require the defining module to have
/// initialized. Every other export (a class, an assignment, a type alias, a
/// re-export, a decorated function) is a value stored by the body and does.
/// A decorated `def` rebinds the name to the decorator's result at runtime,
/// and a `def` inside module-level control flow binds only when that block
/// runs; the lowerer exports both through the module global table, so their
/// edges must stay hard (see [`initializer_edge_is_soft`]).
fn module_callable_names(module: &ast::ModModule, module_name: &str) -> HashSet<String> {
    let rebound = lower::module_rebound_function_names(&module.body, module_name);
    module
        .body
        .iter()
        .filter_map(|stmt| match stmt {
            ast::Stmt::FunctionDef(s)
                if lower::module_def_binds_function_handle(&s.decorator_list) =>
            {
                Some(s.name.to_string())
            }
            ast::Stmt::AsyncFunctionDef(s)
                if lower::module_def_binds_function_handle(&s.decorator_list) =>
            {
                Some(s.name.to_string())
            }
            _ => None,
        })
        .filter(|name| !rebound.contains(name))
        .collect()
}

/// Callable exports of every unit, following explicit and star re-exports.
///
/// A package initializer often only re-exports its implementation module
/// (`numpy/linalg/__init__.py` does `from ._linalg import *`). Importing
/// `matrix_power` from that package binds the same compiled function handle as
/// importing it from `_linalg`, so the re-export must be recognized before an
/// edge can be called soft. Only names bound to a compiled function handle are
/// propagated (see [`module_callable_names`]): classes, decorated functions
/// and plain assignments stay values that need the defining body to have run.
fn initializer_callable_names(
    units: &[LoadedModule],
    by_name: &HashMap<String, usize>,
) -> HashMap<usize, HashSet<String>> {
    fn collect(
        index: usize,
        units: &[LoadedModule],
        by_name: &HashMap<String, usize>,
        cache: &mut HashMap<usize, HashSet<String>>,
        visiting: &mut HashSet<usize>,
    ) -> HashSet<String> {
        if let Some(cached) = cache.get(&index) {
            return cached.clone();
        }
        if !visiting.insert(index) {
            return HashSet::new();
        }
        let unit = &units[index];
        let mut names = module_callable_names(&unit.module, &unit.name);
        let mut imports = Vec::new();
        collect_initializer_imports(&unit.module.body, &unit.name, &unit.package, &mut imports);
        for (module, kind) in imports {
            let Some(&dep) = by_name.get(&module) else {
                continue;
            };
            if dep == index {
                continue;
            }
            let dep_names = collect(dep, units, by_name, cache, visiting);
            if let ModuleImportKind::Members(members) = kind {
                for name in members {
                    if name == "*" {
                        names.extend(dep_names.iter().cloned());
                    } else if !by_name.contains_key(&format!("{module}.{name}"))
                        && dep_names.contains(&name)
                    {
                        names.insert(name);
                    }
                }
            }
        }
        visiting.remove(&index);
        cache.insert(index, names.clone());
        names
    }

    let mut cache = HashMap::new();
    for index in 0..units.len() {
        let mut visiting = HashSet::new();
        collect(index, units, by_name, &mut cache, &mut visiting);
    }
    cache
}

/// Whether the importer's module body can initialize before `dep`'s.
///
/// Only a `from dep import name` where every imported `name` is a top-level,
/// undecorated `def` in `dep` qualifies: the lowerer binds those to direct
/// handles, so running the importer's body first cannot observe a missing
/// value (see [`module_callable_names`]). A module alias, a star import, a
/// submodule binding, an assignment/value export, a decorated function, a
/// definition inside module-level control flow and every edge added by preload
/// (extension support, deferred discovery) are conservative: the importer may
/// read the target's namespace and must stay after it. The exception is an
/// edge linked from a *nested* import: its statement runs only when the
/// enclosing function does, never while the importer's body initializes, so it
/// may be relaxed to break a cycle.
fn initializer_edge_is_soft(
    units: &[LoadedModule],
    by_name: &HashMap<String, usize>,
    callables: &HashMap<usize, HashSet<String>>,
    importer: usize,
    dep: usize,
) -> bool {
    if units[importer].deferred_deps.contains(&dep) {
        return true;
    }
    let dep_unit = &units[dep];
    let callable = callables.get(&dep).cloned().unwrap_or_default();
    let mut imports = Vec::new();
    collect_initializer_imports(
        &units[importer].module.body,
        &units[importer].name,
        &units[importer].package,
        &mut imports,
    );
    let mut saw_edge = false;
    for (module, kind) in imports {
        if module == dep_unit.name {
            match &kind {
                ModuleImportKind::ModuleAlias => return false,
                ModuleImportKind::Members(names) => {
                    if names.is_empty() {
                        // `from dep import ()` cannot occur; be conservative.
                        return false;
                    }
                    for name in names {
                        if name.as_str() == "*"
                            || by_name.contains_key(&format!("{module}.{name}"))
                            || !callable.contains(name)
                        {
                            return false;
                        }
                    }
                    saw_edge = true;
                }
            }
            continue;
        }
        // `from base import name` where `base.name` is `dep`: the scan linked
        // the submodule, not a package attribute, so the importer needs the
        // submodule's body (module alias).
        if let Some((base, member)) = dep_unit.name.rsplit_once('.') {
            if module == base {
                if let ModuleImportKind::Members(names) = &kind {
                    if names.iter().any(|name| name.as_str() == member) {
                        return false;
                    }
                }
            }
        }
    }
    saw_edge
}

/// One ordering edge between module bodies.
///
/// `dep -> importer` means the dependency usually initializes first. A soft
/// edge only binds compiled function/class handles and may be dropped to break
/// a cycle; constraint edges encode "the package body must initialize before
/// this late helper".
struct InitializerEdge {
    dep: usize,
    importer: usize,
    soft: bool,
    dropped: bool,
}

/// Forward reachability over the currently active ordering edges.
///
/// The direction is `dependency -> importer`, so a path from a late unit to
/// its ancestor package closes that constraint's cycle.
fn initializer_reachable(
    start: usize,
    outgoing: &[Vec<usize>],
    edges: &[InitializerEdge],
    placed: &[bool],
) -> HashSet<usize> {
    let mut seen = HashSet::new();
    let mut pending = vec![start];
    while let Some(index) = pending.pop() {
        if !seen.insert(index) {
            continue;
        }
        for &edge in &outgoing[index] {
            if edges[edge].dropped {
                continue;
            }
            let importer = edges[edge].importer;
            if !placed[importer] {
                pending.push(importer);
            }
        }
    }
    seen
}

/// Imports of `module` in `stmts` that execute while the owning module body
/// initializes.
///
/// Direct imports, module-level control flow and class bodies run during
/// module initialization; function bodies do not and are skipped. Used to
/// decide whether a reversed package/submodule cycle is safe: every import of
/// the delayed submodule must be a top-level `from ... import ...` so its
/// binding stores can move to an initializer segment.
fn imports_module_during_init(stmts: &[ast::Stmt], package: &str, module: &str) -> bool {
    for stmt in stmts {
        match stmt {
            ast::Stmt::Import(s) => {
                if s.names.iter().any(|alias| alias.name.as_str() == module) {
                    return true;
                }
            }
            ast::Stmt::ImportFrom(s) => {
                let level = s.level.as_ref().map(|level| level.to_u32()).unwrap_or(0);
                if let Ok(resolved) = lower::resolve_import_name(
                    level,
                    s.module.as_ref().map(|module| module.as_str()),
                    package,
                ) {
                    if resolved == module {
                        return true;
                    }
                }
            }
            ast::Stmt::FunctionDef(_) | ast::Stmt::AsyncFunctionDef(_) => {}
            ast::Stmt::ClassDef(s) => {
                if imports_module_during_init(&s.body, package, module) {
                    return true;
                }
            }
            ast::Stmt::If(s) => {
                if imports_module_during_init(&s.body, package, module)
                    || imports_module_during_init(&s.orelse, package, module)
                {
                    return true;
                }
            }
            ast::Stmt::For(s) => {
                if imports_module_during_init(&s.body, package, module)
                    || imports_module_during_init(&s.orelse, package, module)
                {
                    return true;
                }
            }
            ast::Stmt::AsyncFor(s) => {
                if imports_module_during_init(&s.body, package, module)
                    || imports_module_during_init(&s.orelse, package, module)
                {
                    return true;
                }
            }
            ast::Stmt::While(s) => {
                if imports_module_during_init(&s.body, package, module)
                    || imports_module_during_init(&s.orelse, package, module)
                {
                    return true;
                }
            }
            ast::Stmt::With(s) => {
                if imports_module_during_init(&s.body, package, module) {
                    return true;
                }
            }
            ast::Stmt::AsyncWith(s) => {
                if imports_module_during_init(&s.body, package, module) {
                    return true;
                }
            }
            ast::Stmt::Try(s) => {
                if imports_module_during_init(&s.body, package, module)
                    || imports_module_during_init(&s.orelse, package, module)
                    || imports_module_during_init(&s.finalbody, package, module)
                {
                    return true;
                }
                for handler in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if imports_module_during_init(&handler.body, package, module) {
                        return true;
                    }
                }
            }
            ast::Stmt::TryStar(s) => {
                if imports_module_during_init(&s.body, package, module)
                    || imports_module_during_init(&s.orelse, package, module)
                    || imports_module_during_init(&s.finalbody, package, module)
                {
                    return true;
                }
                for handler in &s.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if imports_module_during_init(&handler.body, package, module) {
                        return true;
                    }
                }
            }
            ast::Stmt::Match(s) => {
                for case in &s.cases {
                    if imports_module_during_init(&case.body, package, module) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether a top-level compound statement imports `module` from a block that
/// executes during module initialization.
fn compound_imports_module(stmt: &ast::Stmt, package: &str, module: &str) -> bool {
    match stmt {
        ast::Stmt::ClassDef(s) => imports_module_during_init(&s.body, package, module),
        ast::Stmt::If(s) => {
            imports_module_during_init(&s.body, package, module)
                || imports_module_during_init(&s.orelse, package, module)
        }
        ast::Stmt::For(s) => {
            imports_module_during_init(&s.body, package, module)
                || imports_module_during_init(&s.orelse, package, module)
        }
        ast::Stmt::AsyncFor(s) => {
            imports_module_during_init(&s.body, package, module)
                || imports_module_during_init(&s.orelse, package, module)
        }
        ast::Stmt::While(s) => {
            imports_module_during_init(&s.body, package, module)
                || imports_module_during_init(&s.orelse, package, module)
        }
        ast::Stmt::With(s) => imports_module_during_init(&s.body, package, module),
        ast::Stmt::AsyncWith(s) => imports_module_during_init(&s.body, package, module),
        ast::Stmt::Try(s) => {
            imports_module_during_init(&s.body, package, module)
                || imports_module_during_init(&s.orelse, package, module)
                || imports_module_during_init(&s.finalbody, package, module)
                || s.handlers.iter().any(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    imports_module_during_init(&handler.body, package, module)
                })
        }
        ast::Stmt::TryStar(s) => {
            imports_module_during_init(&s.body, package, module)
                || imports_module_during_init(&s.orelse, package, module)
                || imports_module_during_init(&s.finalbody, package, module)
                || s.handlers.iter().any(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    imports_module_during_init(&handler.body, package, module)
                })
        }
        ast::Stmt::Match(s) => s
            .cases
            .iter()
            .any(|case| imports_module_during_init(&case.body, package, module)),
        _ => false,
    }
}

/// Whether the module-level `from ... import ...` statement names the
/// submodule `dep` of the package whose `__package__` is `package`.
///
/// `from ._path import Path` resolves straight to `pkg._path`. `from . import
/// sub` (`module` is `None`) resolves to the package itself and names the
/// submodule through one of the imported aliases, exactly like CPython's
/// import machinery binds `pkg.sub` for that spelling.
fn from_import_names_submodule(import: &ast::StmtImportFrom, package: &str, dep: &str) -> bool {
    let level = import
        .level
        .as_ref()
        .map(|level| level.to_u32())
        .unwrap_or(0);
    let Ok(module) = lower::resolve_import_name(
        level,
        import.module.as_ref().map(|module| module.as_str()),
        package,
    ) else {
        return false;
    };
    if module == dep {
        return true;
    }
    let Some((_, leaf)) = dep.rsplit_once('.') else {
        return false;
    };
    if format!("{module}.{leaf}") != dep {
        return false;
    }
    import.names.iter().any(|alias| alias.name.as_str() == leaf)
}

/// Whether `package` may initialize before the submodule `unit` it imports,
/// even though `unit` names `package` as a late (cycle) import.
///
/// `zipfile/__init__.py` defines everything and only then does
/// `from ._path import Path, CompleteDirs`; `zipfile/_path/__init__.py`
/// subclasses `zipfile.ZipFile` while initializing. CPython therefore runs the
/// package body's prefix first, then the submodule, then the package's last
/// import statement. Hydro runs a whole module body as one initializer, so the
/// order is package first, and the package's import bindings are published by
/// an extra initializer segment.
///
/// `pkgx/__init__.py` is the same shape with a module-identity import: it
/// defines `_NoValue = 42` and then does `from . import sub`, and
/// `pkgx/sub.py` reads `_NoValue` back at definition time (`def f(x=_NoValue)`).
/// Running the submodule first leaves the package global table empty, so the
/// read resolves to nothing; the package body's prefix must run first.
///
/// The reversal is only safe when every import of the submodule is a direct
/// top-level `from <submodule> import ...` or `from . import <submodule>`, the
/// package body never reads the imported names while it initializes, and those
/// imports are the *tail* of the module body (the `zipfile` shape). A package
/// that defines more names after the import keeps the established
/// submodule-first order: its later definitions must stay in the package body,
/// not move to the deferred segment (`pkg/__init__.py` imports `run` first and
/// defines `greeting` afterwards, and `pkg.child` resolves `greeting` late from
/// a function).
fn deferrable_cycle_import(units: &[LoadedModule], package: usize, unit: usize) -> bool {
    let p = &units[package];
    let dep = units[unit].name.as_str();
    let mut saw = false;
    let mut first_import: Option<usize> = None;
    for (position, stmt) in p.module.body.iter().enumerate() {
        match stmt {
            ast::Stmt::Import(s) => {
                if s.names.iter().any(|alias| alias.name.as_str() == dep) {
                    return false;
                }
            }
            ast::Stmt::ImportFrom(s) => {
                if !from_import_names_submodule(s, &p.package, dep) {
                    continue;
                }
                if s.names.iter().any(|alias| alias.name.as_str() == "*") {
                    return false;
                }
                for alias in &s.names {
                    let binding = alias
                        .asname
                        .as_ref()
                        .map(|name| name.as_str())
                        .unwrap_or(alias.name.as_str());
                    if lower::module_references_name(&p.module.body, binding) {
                        return false;
                    }
                }
                first_import.get_or_insert(position);
                saw = true;
            }
            ast::Stmt::FunctionDef(_) | ast::Stmt::AsyncFunctionDef(_) => {}
            other => {
                if compound_imports_module(other, &p.package, dep) {
                    return false;
                }
            }
        }
    }
    if !saw {
        return false;
    }
    // The package must run all of its own definitions before the submodule:
    // every statement after the first import of the submodule must itself be
    // such an import (the `zipfile` tail). A package that defines more names
    // after the import keeps the established submodule-first order, and those
    // definitions must not move into the deferred segment (`pkg/__init__.py`:
    // `from .child import run` followed by `def greeting`).
    let Some(first) = first_import else {
        return false;
    };
    for stmt in &p.module.body[first..] {
        let ast::Stmt::ImportFrom(s) = stmt else {
            return false;
        };
        if !from_import_names_submodule(s, &p.package, dep) {
            return false;
        }
    }
    true
}

/// Package/submodule cycles whose package must initialize before the
/// submodule: `(package index, submodules)`. See
/// [`deferrable_cycle_import`].
pub(crate) fn reversed_cycle_imports(units: &[LoadedModule]) -> HashMap<usize, Vec<usize>> {
    let by_name: HashMap<&str, usize> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| (unit.name.as_str(), index))
        .collect();
    let mut reversed: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, unit) in units.iter().enumerate() {
        for late in &unit.late {
            let Some(&package) = by_name.get(late.as_str()) else {
                continue;
            };
            if package == index {
                continue;
            }
            let ancestor = unit.name.len() > late.len()
                && unit.name.starts_with(late.as_str())
                && unit.name.as_bytes().get(late.len()) == Some(&b'.');
            if !ancestor {
                continue;
            }
            if !units[package].deps.contains(&index) {
                continue;
            }
            if !deferrable_cycle_import(units, package, index) {
                continue;
            }
            let entries = reversed.entry(package).or_default();
            if !entries.contains(&index) {
                entries.push(index);
            }
        }
    }
    reversed
}

/// Orders the module bodies so a unit that reads a partially initialized
/// ancestor package initializes after that package.
///
/// CPython runs a package body incrementally: when `pkg/__init__.py` imports
/// `pkg.lib`, the package's already-executed prefix is visible to every module
/// reached from there. Hydro runs a whole module body as one initializer, and
/// the scan normally places every imported unit before its importer, so a
/// helper reached through `pkg.lib` (`numpy._typing._dtype_like`, which reads
/// `numpy.dtype`) would run before `pkg/__init__.py` had published anything.
///
/// A unit whose `late` set names an ancestor package it does not depend on
/// directly is therefore constrained to run after that package. The dependency
/// graph can then contain a cycle (`pkg` -> `lib` -> ... -> helper -> `pkg`);
/// an edge that only binds compiled `def`/`class` handles is soft and may be
/// dropped to break it. A module that imports functions from the delayed
/// subtree still binds them directly, so it can initialize before the subtree
/// body; a value/alias/module-alias import keeps the edge and the cycle falls
/// back to the previous order. The entry unit always stays last.
///
/// A package that imports the submodule only at its end, after its own
/// definitions (`zipfile`), is the mirror image: the submodule's class bases
/// need the package's already-executed prefix, so the package is constrained
/// first and its import edge is soft. `reversed` holds those pairs; the
/// lowerer moves the package's binding stores to an extra initializer segment
/// that runs after the submodule.
pub(crate) fn unit_initializer_order(
    units: &[LoadedModule],
    entry: usize,
    reversed: &HashMap<usize, Vec<usize>>,
) -> Vec<usize> {
    let count = units.len();
    let debug = std::env::var_os("HYDRO_DEBUG_INIT_ORDER").is_some();
    if debug {
        for (index, unit) in units.iter().enumerate() {
            eprintln!(
                "init-unit {index} {} deps={:?} soft={:?} late={:?}",
                unit.name, unit.deps, unit.deferred_deps, unit.late
            );
        }
    }
    let identity: Vec<usize> = (0..count).collect();
    let by_name: HashMap<String, usize> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| (unit.name.clone(), index))
        .collect();

    // Constraint edges `package -> unit`: the package body must run first.
    let mut constraints: Vec<(usize, usize)> = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        for late in &unit.late {
            let Some(&package) = by_name.get(late) else {
                continue;
            };
            if package == index || package == entry {
                continue;
            }
            let ancestor = unit.name.len() > late.len()
                && unit.name.starts_with(late.as_str())
                && unit.name.as_bytes().get(late.len()) == Some(&b'.');
            // A `late` module is normally assumed to initialize after this
            // unit; its members are read through the runtime global table only
            // when this unit's functions run. That assumption breaks when the
            // unit imports the late module while its own body initializes (a
            // module-level `from .context import reduction` whose base was
            // still initializing): the read then happens before the target
            // published the name, as `multiprocessing.connection` reading
            // `context.reduction` does. Such a target must initialize first
            // even when it is not an ancestor package.
            let reads_during_init =
                imports_module_during_init(&unit.module.body, &unit.package, late);
            if !ancestor && !reads_during_init {
                continue;
            }
            // A submodule the package body imports directly is part of the
            // existing "run it before the body" contract; moving it after the
            // body would leave the package's own import reads uninitialized.
            // Only a *hard* dependency blocks the constraint here: a nested
            // (soft) import is exactly the case this constraint reorders.
            let hard_dep = units[package].deps.contains(&index)
                && !units[package].deferred_deps.contains(&index);
            if hard_dep {
                continue;
            }
            if !constraints.contains(&(package, index)) {
                constraints.push((package, index));
            }
        }
    }
    // Deferred-cycle packages: the package body runs first, its import of the
    // submodule is published by a later segment, so the dependency edge is
    // relaxed instead of forcing the submodule first.
    for (&package, submodules) in reversed {
        if package == entry {
            continue;
        }
        for &unit in submodules {
            if unit != package && !constraints.contains(&(package, unit)) {
                constraints.push((package, unit));
            }
        }
    }
    // A dependency linked from a nested import runs at call time in CPython,
    // never while the importer's body initializes. When the target nevertheless
    // reads the importer back at *its* module level (a lazy two-way pair such
    // as `import_helper` -> `script_helper` -> `import_helper`, or
    // `concurrent.futures` -> `thread` -> `concurrent.futures`), the importer
    // must initialize first; the dependency edge is soft (it is listed in
    // `deferred_deps`), so the ordering drops it and runs the target after the
    // importer.
    for (importer, unit) in units.iter().enumerate() {
        for &dep in &unit.deferred_deps {
            if dep >= count || dep == importer || dep == entry || importer == entry {
                continue;
            }
            if !units[dep].late.iter().any(|late| late == &unit.name) {
                continue;
            }
            if !constraints.contains(&(importer, dep)) {
                constraints.push((importer, dep));
            }
        }
    }
    if constraints.is_empty() {
        if debug {
            eprintln!("init-constraints: none");
        }
        return identity;
    }
    if debug {
        eprintln!("init-constraints: {constraints:?}");
    }

    let callable = initializer_callable_names(units, &by_name);
    let mut edges: Vec<InitializerEdge> = Vec::new();
    for (importer, unit) in units.iter().enumerate() {
        for &dep in &unit.deps {
            if dep >= count || dep == importer {
                continue;
            }
            edges.push(InitializerEdge {
                dep,
                importer,
                soft: initializer_edge_is_soft(units, &by_name, &callable, importer, dep)
                    || reversed
                        .get(&importer)
                        .is_some_and(|submodules| submodules.contains(&dep)),
                dropped: false,
            });
        }
    }
    // A "package first" constraint is only useful when some soft edge on the
    // cycle can be relaxed. If the late helper can reach its package through
    // hard edges alone (a package and its `_core` subpackage import each other
    // through module aliases), no reordering can satisfy both; keep the
    // dependency-scan order for that helper and drop the constraint before it
    // can move unrelated modules.
    let unplaced = vec![false; count];
    let mut hard_outgoing: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (index, edge) in edges.iter().enumerate() {
        if !edge.soft {
            hard_outgoing[edge.dep].push(index);
        }
    }
    constraints.retain(|&(package, unit)| {
        !initializer_reachable(unit, &hard_outgoing, &edges, &unplaced).contains(&package)
    });
    if debug {
        eprintln!("init-constraints-hard: {constraints:?}");
        for (index, edge) in edges.iter().enumerate() {
            eprintln!(
                "init-edge {index} {} -> {} soft={}",
                units[edge.dep].name, units[edge.importer].name, edge.soft
            );
        }
    }
    if constraints.is_empty() {
        if debug {
            eprintln!("init-constraints: none after hard filter");
        }
        return identity;
    }

    let mut constraint_edges: Vec<usize> = Vec::with_capacity(constraints.len());
    for &(dep, importer) in &constraints {
        if dep >= count || importer >= count || dep == importer {
            continue;
        }
        constraint_edges.push(edges.len());
        edges.push(InitializerEdge {
            dep,
            importer,
            soft: false,
            dropped: false,
        });
    }

    let mut degrees = vec![0usize; count];
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (index, edge) in edges.iter().enumerate() {
        if edge.dropped {
            continue;
        }
        degrees[edge.importer] += 1;
        outgoing[edge.dep].push(index);
    }

    let mut placed = vec![false; count];
    let mut order: Vec<usize> = Vec::with_capacity(count);
    let mut ready: std::collections::BinaryHeap<std::cmp::Reverse<usize>> = (0..count)
        .filter(|&index| index != entry && degrees[index] == 0)
        .map(std::cmp::Reverse)
        .collect();
    loop {
        while let Some(std::cmp::Reverse(index)) = ready.pop() {
            if placed[index] || index == entry {
                continue;
            }
            placed[index] = true;
            order.push(index);
            for &edge in &outgoing[index] {
                if edges[edge].dropped {
                    continue;
                }
                let importer = edges[edge].importer;
                if placed[importer] || importer == entry {
                    continue;
                }
                degrees[importer] -= 1;
                if degrees[importer] == 0 {
                    ready.push(std::cmp::Reverse(importer));
                }
            }
        }
        if order.len() + 1 >= count {
            break;
        }
        // A soft edge is droppable only when it lies on a path from a
        // constrained (late) unit back to its ancestor package: dropping an
        // unrelated edge would reorder modules that are not part of this
        // approximation.
        let mut candidate = None;
        'edges: for (index, edge) in edges.iter().enumerate() {
            if edge.dropped || !edge.soft || placed[edge.dep] || placed[edge.importer] {
                continue;
            }
            for &constraint in &constraint_edges {
                let constrained = &edges[constraint];
                if constrained.dropped {
                    continue;
                }
                let (package, unit) = (constrained.dep, constrained.importer);
                if package == entry || unit == entry || placed[package] || placed[unit] {
                    continue;
                }
                let from_unit = initializer_reachable(unit, &outgoing, &edges, &placed);
                if !from_unit.contains(&edge.dep) {
                    continue;
                }
                let from_importer =
                    initializer_reachable(edge.importer, &outgoing, &edges, &placed);
                if from_importer.contains(&package) || edge.importer == package {
                    candidate = Some(index);
                    break 'edges;
                }
            }
        }
        let index = if let Some(index) = candidate {
            index
        } else {
            // No soft boundary exists for a cycle (for example a package and
            // its `_core` subpackage that import each other through module
            // aliases). Give up that particular "package first" constraint
            // instead of blocking the package itself: the directly imported
            // subtree keeps the previous, dependency-scan order.
            let fallback = constraint_edges.iter().copied().find(|&constraint| {
                let constrained = &edges[constraint];
                !constrained.dropped
                    && !placed[constrained.dep]
                    && !placed[constrained.importer]
                    && initializer_reachable(constrained.importer, &outgoing, &edges, &placed)
                        .contains(&constrained.dep)
            });
            let Some(index) = fallback else {
                break;
            };
            index
        };
        edges[index].dropped = true;
        let importer = edges[index].importer;
        degrees[importer] -= 1;
        if degrees[importer] == 0 && importer != entry {
            ready.push(std::cmp::Reverse(importer));
        }
    }
    for (index, is_placed) in placed.iter().enumerate() {
        if index != entry && !*is_placed {
            order.push(index);
        }
    }
    order.push(entry);
    if debug {
        eprintln!(
            "init-order: {:?}",
            order
                .iter()
                .map(|&index| units[index].name.as_str())
                .collect::<Vec<_>>()
        );
        eprintln!(
            "init-dropped: {:?}",
            edges
                .iter()
                .enumerate()
                .filter(|(_, edge)| edge.dropped)
                .map(|(index, edge)| (
                    index,
                    units[edge.dep].name.as_str(),
                    units[edge.importer].name.as_str()
                ))
                .collect::<Vec<_>>()
        );
    }
    order
}

/// Whether an entry unit is driven by the unittest protocol.
///
/// CPython's module namespace is complete, and the protocol reads it through
/// `sys.modules['__main__']`: `doctest.DocTestSuite()` takes its tests and
/// globals from `__test__` and the other module attributes, and
/// `TestLoader.loadTestsFromModule` inspects the namespace. A source file that
/// defines a module-level `load_tests(loader, tests, pattern)` hook or calls
/// `unittest.main()` is therefore a unittest module even when it is the entry
/// program, and must publish the same namespace an imported module does.
///
/// Only module-level control flow is inspected: a `unittest.main()` call
/// inside a function or class body belongs to that object, not to the module
/// driver.
fn entry_unit_is_unittest_module(body: &[ast::Stmt]) -> bool {
    body.iter().any(|stmt| match stmt {
        ast::Stmt::FunctionDef(s) => s.name.as_str() == "load_tests",
        ast::Stmt::AsyncFunctionDef(s) => s.name.as_str() == "load_tests",
        ast::Stmt::Expr(s) => {
            matches!(&*s.value, ast::Expr::Call(call)
            if matches!(
                &*call.func,
                ast::Expr::Attribute(attribute)
                    if attribute.attr.as_str() == "main"
                        && matches!(
                            &*attribute.value,
                            ast::Expr::Name(name) if name.id.as_str() == "unittest"
                        )
            ))
        }
        ast::Stmt::If(s) => {
            entry_unit_is_unittest_module(&s.body) || entry_unit_is_unittest_module(&s.orelse)
        }
        ast::Stmt::For(s) => {
            entry_unit_is_unittest_module(&s.body) || entry_unit_is_unittest_module(&s.orelse)
        }
        ast::Stmt::AsyncFor(s) => {
            entry_unit_is_unittest_module(&s.body) || entry_unit_is_unittest_module(&s.orelse)
        }
        ast::Stmt::While(s) => {
            entry_unit_is_unittest_module(&s.body) || entry_unit_is_unittest_module(&s.orelse)
        }
        ast::Stmt::With(s) => entry_unit_is_unittest_module(&s.body),
        ast::Stmt::AsyncWith(s) => entry_unit_is_unittest_module(&s.body),
        ast::Stmt::Match(s) => s
            .cases
            .iter()
            .any(|case| entry_unit_is_unittest_module(&case.body)),
        ast::Stmt::Try(s) => {
            entry_unit_is_unittest_module(&s.body)
                || s.handlers.iter().any(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    entry_unit_is_unittest_module(&handler.body)
                })
                || entry_unit_is_unittest_module(&s.orelse)
                || entry_unit_is_unittest_module(&s.finalbody)
        }
        ast::Stmt::TryStar(s) => {
            entry_unit_is_unittest_module(&s.body)
                || s.handlers.iter().any(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    entry_unit_is_unittest_module(&handler.body)
                })
                || entry_unit_is_unittest_module(&s.orelse)
                || entry_unit_is_unittest_module(&s.finalbody)
        }
        _ => false,
    })
}

/// Lowers every loaded module in dependency order and links the results.
///
/// The module bodies of imported units become [`Program::initializers`] and run
/// before the entry module. They follow the dependency order, except that a
/// unit that reads a partially initialized ancestor package is placed after
/// that package ([`unit_initializer_order`]). Namespace packages in
/// `namespaces` have no unit: they are exposed as empty user modules and never
/// produce an initializer.
fn lower_modules(
    units: &[LoadedModule],
    namespaces: &[String],
    compat_runtime_errors: bool,
    prune_request: Option<prune::PruneRequest<'_>>,
) -> Result<Program, Vec<Diagnostic>> {
    let entry_index = units.len() - 1;
    // Reversed package/submodule cycles and the initializer order they imply.
    // Both are derived from the scan (deps/late/AST), so they are known before
    // any unit is lowered; the lowerer needs the deferred module names.
    let reversed = reversed_cycle_imports(units);
    let initializer_order = unit_initializer_order(units, entry_index, &reversed);
    let unit_by_name: HashMap<String, usize> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| (unit.name.clone(), index))
        .collect();
    let mut all_functions: Vec<hydro_ir::Function> = Vec::new();
    // Per-unit function-id ranges, top-level module function bindings and
    // module global keys, carried to the HS5 pruning pass.
    let mut unit_ranges: Vec<(usize, usize)> = Vec::with_capacity(units.len());
    let mut unit_top_level: Vec<HashMap<String, FunctionId>> = Vec::with_capacity(units.len());
    let mut unit_module_keys: Vec<String> = Vec::with_capacity(units.len());
    let mut exports: Vec<HashMap<String, lower::UserExport>> = vec![HashMap::new(); units.len()];
    // Whether each unit installs names into its own namespace at runtime;
    // importers of such a module bind unknown members late.
    let mut dynamic_units: Vec<bool> = vec![false; units.len()];
    // PEP 562 hooks each unit defines, so importers bind a missing member to a
    // runtime module-attribute fetch. `dir(module)` reads the `__dir__` global
    // at runtime, so it needs no compile-time metadata.
    let mut getattr_units: Vec<bool> = vec![false; units.len()];
    let mut optional_units: Vec<HashSet<String>> = vec![HashSet::new(); units.len()];
    // Compiled-extension paths each unit star-imports (directly or through a
    // star-imported module); importers inherit them so unknown members bind to
    // lazy extension reads.
    let mut extension_star_units: Vec<Vec<String>> = vec![Vec::new(); units.len()];
    // Module objects each unit re-exports under a module-level name
    // (`from . import reduction` in a package submodule), so importers bind the
    // module value itself instead of reading the source global table.
    let mut module_alias_units: Vec<HashMap<String, String>> = vec![HashMap::new(); units.len()];
    // Module body of each unit, in unit (lowering) order. The initializer list
    // is derived separately because a package body can need a module that must
    // itself run after the package (see `unit_initializer_order`).
    let mut initializer_by_unit: Vec<Option<FunctionId>> = vec![None; units.len()];
    // Extra deferred-import initializer segments of each unit, in source
    // order, with the unit indices each must run after.
    let mut segments_by_unit: Vec<Vec<(FunctionId, Vec<usize>)>> = vec![Vec::new(); units.len()];
    let mut entry_main = 0;
    let mut class_registry: HashMap<(String, String), (FunctionId, lower::CallSignature)> =
        HashMap::new();
    let mut function_registry: HashMap<FunctionId, lower::CallSignature> = HashMap::new();

    for (index, unit) in units.iter().enumerate() {
        let base = all_functions.len() as FunctionId;
        let mut infer = Infer::new();
        // The entry unit of a project compile runs the compile-time checks for
        // definitely-invalid call/iteration shapes; imported (third-party and
        // stdlib) units and compatibility harnesses (`HYDRO_TYPES=none`) keep
        // exact runtime semantics. See `docs/STRICT_TYPING.md`.
        let entry_checks = index == entry_index && strict_checks_enabled();
        infer.set_strict_calls(entry_checks);
        let mut lowerer = Lowerer::new(&unit.source, &unit.display, &mut infer);
        lowerer.set_strict_checks(entry_checks);
        lowerer.set_templates(&unit.templates);
        lowerer.set_run_calls(unit.run_calls.clone());
        lowerer.set_run_def_offsets(unit.run_def_offsets.clone());
        lowerer.set_fid_base(base);
        // Imported units may be read by name from their global table while
        // they are still initializing, so they mirror every module-level
        // binding. The entry module has no importers: mirroring every
        // assignment would add a global store to every loop iteration, so it
        // mirrors only the names its own functions read (see
        // `Lowerer::collect_function_read_globals`). The exception is a
        // unittest entry unit (`load_tests`/`unittest.main()`): the protocol
        // introspects the complete `sys.modules['__main__']` namespace, which
        // doctest reads for `__test__` and the doctest globals.
        lowerer.set_mirror_all_globals(
            index != entry_index || entry_unit_is_unittest_module(&unit.module.body),
        );
        // Imported units can be monkeypatched through their module object, so
        // their module-level function bindings resolve through the runtime
        // global table at use time. The entry module keeps static linking.
        lowerer.set_dynamic_module_bindings(index != entry_index);
        lowerer.set_imported_classes(class_registry.clone(), function_registry.clone());
        if index != entry_index {
            lowerer.set_dunder_name(&unit.name);
            lowerer.set_package(&unit.package);
            initializer_by_unit[index] = Some(base);
        }
        let mut user_modules = HashMap::new();
        // Linked dependencies whose own unit the loader lowers *after* this
        // one (an import cycle). Their export tables are not computed yet, so
        // a member that is missing from the table is read late from the
        // module's runtime global table instead of being rejected as a missing
        // export (`pandas/core/frame.py` imports
        // `pandas.core.computation.eval.eval` from inside a method while the
        // top-level `pandas` initializer still owns that module's order).
        let mut pending_modules: HashSet<String> = HashSet::new();
        // Package `__init__.py` files import their submodules, which become
        // attributes of the package. Make the whole transitive dependency set
        // visible so `pkg.sub` resolves after `import pkg`.
        let mut visible: Vec<usize> = Vec::new();
        let mut pending: Vec<usize> = unit.deps.clone();
        while let Some(dep_index) = pending.pop() {
            if visible.contains(&dep_index) {
                continue;
            }
            visible.push(dep_index);
            pending.extend_from_slice(&units[dep_index].deps);
        }
        let mut visible_aliases: HashMap<String, HashMap<String, String>> = HashMap::new();
        for dep_index in visible {
            let dep = &units[dep_index];
            if dep_index >= index {
                pending_modules.insert(dep.name.clone());
            }
            if !module_alias_units[dep_index].is_empty() {
                visible_aliases.insert(dep.name.clone(), module_alias_units[dep_index].clone());
            }
            user_modules.insert(
                dep.name.clone(),
                UserModule {
                    name: dep.name.clone(),
                    exports: exports[dep_index].clone(),
                    all: effective_module_all(units, &exports, dep_index, &mut HashSet::new()),
                    dynamic_globals: dynamic_units[dep_index],
                    extension_stars: extension_star_units[dep_index].clone(),
                    module_getattr: getattr_units[dep_index],
                    optional_names: optional_units[dep_index].clone(),
                },
            );
        }
        // Namespace packages resolved anywhere in this program are importable
        // names with no body and no exports.
        for namespace in namespaces {
            user_modules
                .entry(namespace.clone())
                .or_insert_with(|| UserModule {
                    name: namespace.clone(),
                    exports: HashMap::new(),
                    all: None,
                    dynamic_globals: false,
                    extension_stars: Vec::new(),
                    module_getattr: false,
                    optional_names: HashSet::new(),
                });
        }
        lowerer.set_user_modules(user_modules);
        lowerer.set_imported_module_aliases(visible_aliases);
        // Modules this unit imports but cannot link (an initializing ancestor
        // package): their members are read late from the runtime global table.
        lowerer.set_late_modules(unit.late.iter().cloned().collect());
        // Linked dependencies ordered after this unit by an import cycle:
        // their export tables are not computed yet.
        lowerer.set_pending_modules(pending_modules);
        // Modules imported only from nested blocks: the scan recorded them
        // without loading them, so their names bind to the runtime stub. An
        // unresolved `from base import member` records the real base module
        // (with its member), never a synthetic `base.member` submodule path.
        lowerer.set_deferred_imports(
            unit.deferred
                .iter()
                .map(|(module, _)| module.clone())
                .collect(),
        );
        lowerer.set_conditional_members(unit.conditional_members.iter().cloned().collect());
        // Modules whose body the loader ordered after this unit (a reversed
        // package/submodule cycle): their module-level import bindings move to
        // extra initializer segments.
        let deferred_initializer_modules: HashSet<String> = reversed
            .get(&index)
            .map(|submodules| {
                submodules
                    .iter()
                    .map(|&dep| units[dep].name.clone())
                    .collect()
            })
            .unwrap_or_default();
        lowerer.set_initializer_deferred_modules(deferred_initializer_modules);

        let mut hir = lowerer.lower_module(&unit.module);
        let segments = lowerer.take_module_segments();
        let exported = lowerer.exported_names();
        let dynamic_globals = lowerer.exports_dynamic_globals();
        let module_getattr = lowerer.exports_module_getattr();
        let optional_names = lowerer.optional_import_names();
        let extension_stars = lowerer.exported_extension_stars();
        let module_aliases = lowerer.exported_module_aliases();
        let exported_classes = lowerer.exported_class_signatures();
        let exported_functions = lowerer.exported_function_signatures();
        let top_level_functions = lowerer.global_function_ids();
        let lower_diags = std::mem::take(&mut lowerer.diags);
        drop(lowerer);
        for (class, init, mut signature) in exported_classes {
            signature.default_exprs = vec![None; signature.default_exprs.len()];
            class_registry.insert((unit.name.clone(), class), (init, signature));
        }
        for (id, mut signature) in exported_functions {
            signature.default_exprs = vec![None; signature.default_exprs.len()];
            function_registry.insert(id, signature);
        }
        if !lower_diags.is_empty() {
            return Err(lower_diags);
        }
        segments_by_unit[index] = segments
            .into_iter()
            .map(|(id, module)| {
                let deps = unit_by_name.get(&module).copied().into_iter().collect();
                (id, deps)
            })
            .collect();

        exports[index] = exported;
        dynamic_units[index] = dynamic_globals;
        getattr_units[index] = module_getattr;
        optional_units[index] = optional_names;
        extension_star_units[index] = extension_stars;
        module_alias_units[index] = module_aliases;
        if index != entry_index {
            // Imported units keep one identity per unit: the module body and
            // every nested function are namespaced by the dotted module name,
            // so the runtime can materialize `sys.modules` entries exactly and
            // two modules with the same function name never collide.
            for function in &mut hir.functions {
                function.name = format!("{}.{}", unit.name, function.name);
            }
        }

        // Type-check this unit against placeholders for the already emitted
        // dependencies so cross-module calls see their signatures. Placeholder
        // module bodies are empty and therefore produce no diagnostics.
        let mut combined: Vec<HFunction> = all_functions
            .iter()
            .map(|function| placeholder_function(function, &mut infer))
            .collect();
        combined.extend(hir.functions.iter().cloned());
        let check_hir = LHir {
            source_name: unit.display.clone(),
            functions: combined,
        };
        let checked = sema::check(&check_hir, &mut infer, &unit.display);
        if compat_runtime_errors {
            // The checker still solves operations and widens types before it
            // returns its diagnostics; dropping them lets `emit` lower the
            // same dynamic operations the runtime raises from. See
            // `compat_runtime_errors`.
            drop(checked);
        } else {
            checked?;
        }

        let module_hir = LHir {
            source_name: unit.display.clone(),
            functions: std::mem::take(&mut hir.functions),
        };
        let emitted = sema::emit(&module_hir, &mut infer);
        all_functions.extend(emitted.functions);
        unit_ranges.push((base as usize, all_functions.len()));
        unit_top_level.push(top_level_functions);
        unit_module_keys.push(if index == entry_index {
            "__main__".to_string()
        } else {
            unit.name.clone()
        });
        if index == entry_index {
            entry_main = base;
        }
    }

    let initializers = build_initializers(
        units,
        entry_index,
        &initializer_order,
        &initializer_by_unit,
        &segments_by_unit,
        &reversed,
        0,
    );

    let program = Program {
        source_name: units[entry_index].display.clone(),
        functions: all_functions,
        main: entry_main,
        initializers,
    };
    Ok(match prune_request {
        Some(request) => crate::prune::prune_program(
            program,
            units,
            &unit_ranges,
            &unit_top_level,
            &unit_module_keys,
            entry_index,
            request,
        ),
        None => program,
    })
}

/// Whether `index` may initialize now: every dependency body and every
/// deferred import segment of its dependencies already ran.
///
/// A reversed-cycle dependency is exempt from the body check (it is ordered
/// later on purpose), but its own segments are not: the importer must wait
/// until the dependency's binding segments completed.
fn initializer_unit_ready(
    units: &[LoadedModule],
    reversed: &HashMap<usize, Vec<usize>>,
    placed: &[bool],
    pushed: &[Vec<bool>],
    index: usize,
) -> bool {
    for &dep in &units[index].deps {
        if dep == index || dep >= units.len() {
            continue;
        }
        // A nested import only runs when the enclosing function is called, so
        // `unit_initializer_order` may relax its edge to break an initializer
        // cycle. Honour that decision here as well; otherwise the target's
        // cycle back to the importer keeps `order` from being followed.
        let relaxed = reversed
            .get(&index)
            .is_some_and(|submodules| submodules.contains(&dep))
            || units[index].deferred_deps.contains(&dep);
        if !relaxed && !placed[dep] {
            return false;
        }
        if relaxed && units[index].deferred_deps.contains(&dep) {
            continue;
        }
        if pushed
            .get(dep)
            .is_some_and(|segments| segments.iter().any(|&done| !done))
        {
            return false;
        }
    }
    true
}

/// Pushes every deferred import segment whose unit and dependencies already
/// initialized, in source order per unit.
fn push_initializer_segments(
    segments: &[Vec<(FunctionId, Vec<usize>)>],
    placed: &[bool],
    pushed: &mut [Vec<bool>],
    initializers: &mut Vec<FunctionId>,
) {
    loop {
        let mut progress = false;
        for unit in 0..segments.len() {
            for segment in 0..segments[unit].len() {
                if pushed[unit][segment] {
                    continue;
                }
                if !placed[unit] {
                    break;
                }
                if segment > 0 && !pushed[unit][segment - 1] {
                    break;
                }
                let (id, deps) = &segments[unit][segment];
                let ready = deps.iter().all(|&dep| {
                    placed.get(dep).copied().unwrap_or(false)
                        && pushed
                            .get(dep)
                            .is_none_or(|done| done.iter().all(|&done| done))
                });
                if !ready {
                    break;
                }
                initializers.push(*id);
                pushed[unit][segment] = true;
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
}

/// Interleaves module bodies and deferred import segments.
///
/// Without a reversed cycle the list is exactly the units in
/// [`unit_initializer_order`] order, which keeps the established behaviour.
/// Otherwise a unit's extra segments run as soon as every module they import
/// initialized; an importer of a reversed-cycle package waits for those
/// segments, exactly like CPython waits for the package body to finish its
/// last import statement before another module sees it.
pub(crate) fn build_initializers(
    units: &[LoadedModule],
    entry: usize,
    order: &[usize],
    mains: &[Option<FunctionId>],
    segments: &[Vec<(FunctionId, Vec<usize>)>],
    reversed: &HashMap<usize, Vec<usize>>,
    initialized: usize,
) -> Vec<FunctionId> {
    if reversed.is_empty() {
        return order
            .iter()
            .copied()
            .filter(|&index| index >= initialized)
            .filter_map(|index| mains.get(index).copied().flatten())
            .collect();
    }
    let count = units.len();
    let initialized = initialized.min(count);
    let mut placed = vec![false; count];
    let mut emitted = vec![false; count];
    // A session fragment reuses the units of earlier fragments: they already
    // ran and must not be emitted again.
    for index in 0..initialized {
        placed[index] = true;
        emitted[index] = true;
    }
    let mut pushed: Vec<Vec<bool>> = segments
        .iter()
        .map(|list| vec![false; list.len()])
        .collect();
    let mut initializers = Vec::new();
    let mut pending: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&index| index != entry && index >= initialized)
        .collect();
    loop {
        let mut progress = false;
        let mut next = Vec::new();
        for index in pending {
            if emitted[index] {
                continue;
            }
            if !initializer_unit_ready(units, reversed, &placed, &pushed, index) {
                next.push(index);
                continue;
            }
            if let Some(id) = mains.get(index).copied().flatten() {
                initializers.push(id);
            }
            placed[index] = true;
            emitted[index] = true;
            push_initializer_segments(segments, &placed, &mut pushed, &mut initializers);
            progress = true;
        }
        pending = next;
        if pending.is_empty() || !progress {
            break;
        }
    }
    // A cycle that the constraints could not satisfy keeps the loader order;
    // emit whatever is left, then any remaining segment.
    for index in pending {
        if !emitted[index] {
            if let Some(id) = mains.get(index).copied().flatten() {
                initializers.push(id);
            }
            placed[index] = true;
            emitted[index] = true;
        }
    }
    push_initializer_segments(segments, &placed, &mut pushed, &mut initializers);
    // Defensive: a segment whose unit was skipped above still runs at the end.
    for unit in 0..segments.len() {
        for segment in 0..segments[unit].len() {
            if !pushed[unit][segment] {
                initializers.push(segments[unit][segment].0);
                pushed[unit][segment] = true;
            }
        }
    }
    initializers
}

/// Placeholder HIR for an already emitted dependency function: signature only,
/// empty body and module flag set so return checks are skipped.
///
/// An unannotated parameter was emitted with its inferred (or widened) type,
/// but it has no source contract: the placeholder gives the slot fresh
/// gradual provenance so an importer's call site can still widen a conflict.
/// Variadic parameters keep their list/dict container type.
fn placeholder_function(function: &hydro_ir::Function, inf: &mut Infer) -> HFunction {
    HFunction {
        name: function.name.clone(),
        class_method: false,
        params: function
            .params
            .iter()
            .map(|param| {
                let ty = if param.declared
                    || matches!(param.kind, ParamKind::VarArg | ParamKind::KwArg)
                {
                    Ty::Concrete(param.ty)
                } else {
                    let ty = inf.fresh();
                    inf.mark_gradual(ty);
                    ty
                };
                HParam {
                    local: param.local,
                    name: param.name.clone(),
                    ty,
                    declared: param.declared,
                    default: param.default.clone(),
                    default_expr: None,
                    kind: param.kind,
                }
            })
            .collect(),
        capture_count: function.capture_count,
        ret_ty: Ty::Concrete(function.ret_ty),
        locals: Vec::new(),
        body: Vec::new(),
        is_async: function.is_async,
        is_generator: function.is_generator,
        is_module: true,
        line: 1,
        col: 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_errors_use_the_syntax_code_span_and_help() {
        let diags = check_source("def broken(:\n    pass\n", "test.py").expect_err("parse error");
        assert_eq!(diags.len(), 1, "{diags:?}");
        let diagnostic = &diags[0];
        assert_eq!(diagnostic.code, codes::SYNTAX);
        assert_eq!(diagnostic.line, 1);
        assert!(
            diagnostic.end_col > diagnostic.col,
            "parse span must cover at least one column: {diagnostic:?}"
        );
        assert_eq!(diagnostic.caret_len(), 1);
        assert_eq!(
            diagnostic.help.as_deref(),
            Some("check the Python syntax near this position")
        );
    }

    #[test]
    fn type_errors_from_the_frontend_use_the_type_code() {
        let diags = check_source("x = 1 + 'a'\n", "test.py").expect_err("type error");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code, codes::TYPE);
    }

    #[test]
    fn compile_cache_diagnostics_round_trip() {
        let diagnostics = vec![
            Diagnostic::new("a.py", 1, 2, "first")
                .with_code(codes::TYPE)
                .with_span(6)
                .with_help("fix it"),
            Diagnostic::new("b.py", 10, 3, "second"),
        ];
        let encoded = encode_diagnostics(&diagnostics);
        assert_eq!(decode_diagnostics(&encoded), Some(diagnostics));
        assert_eq!(decode_diagnostics(b"not a cache record"), None);
        assert_eq!(decode_diagnostics(b"HYDC1\x01\x00\x00\x00"), None);
    }

    #[test]
    fn compile_cache_is_opt_in() {
        let _env = env_lock();
        let _guard = EnvVar::unset(COMPILE_CACHE_ENV);
        assert!(compile_cache_slot(Path::new("test.py")).is_none());
    }

    #[test]
    fn hidden_module_locals_use_the_name_code() {
        // An unresolved read is a runtime lookup, so the remaining compile-time
        // `HYD0101` diagnostic is a scope error: a module-level name bound only
        // in a nested block (an exception handler target) is not visible from
        // a function.
        let source = "try:\n    raise ValueError\nexcept ValueError as item:\n    pass\n\
                      def read():\n    return item\n";
        let diags = check_source(source, "test.py").expect_err("hidden module local");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code, codes::NAME);
        assert!(
            diags[0]
                .message
                .contains("is not visible inside a function"),
            "{diags:?}"
        );
    }

    // ------------------------------------------------------------------
    // Module search roots and the vendored standard library
    // ------------------------------------------------------------------

    #[test]
    fn module_search_roots_order_without_a_stdlib_parameter() {
        // Order: importer directory, package root, HYDRO_SITE_PACKAGES,
        // venv/conda site-packages, PYTHONPATH, then the vendored root.
        // Duplicates are dropped after canonicalization.
        let dir = TestDir::new("roots-order");
        let importer = dir.path.join("project");
        let module_root = dir.path.join("package-root");
        let site = dir.path.join("site-packages");
        let pythonpath = dir.path.join("pythonpath");
        let vendored = dir.path.join("vendored").join("py");
        for path in [&importer, &module_root, &site, &pythonpath, &vendored] {
            fs::create_dir_all(path).expect("create search root");
        }

        let roots = module_search_roots_from(
            &importer,
            &module_root,
            Some(site.as_os_str()),
            Some(pythonpath.as_os_str()),
            None,
            None,
            Some(&vendored),
        );
        assert_eq!(
            roots,
            vec![
                importer.clone(),
                module_root.clone(),
                site.clone(),
                pythonpath.clone(),
                vendored.clone()
            ]
        );

        // A repeated entry is searched once; the cached path is canonical.
        let repeated = std::env::join_paths([pythonpath.as_path(), pythonpath.as_path()])
            .expect("join pythonpath");
        let roots = module_search_roots_from(
            &importer,
            &importer,
            None,
            Some(repeated.as_os_str()),
            None,
            None,
            Some(&vendored),
        );
        assert_eq!(roots, vec![importer, pythonpath, vendored]);
    }

    #[test]
    fn hydro_stdlib_is_ignored() {
        // The removed CPython `Lib` environment override named a source tree
        // that was ignored once the runtime became CPython-free; only the
        // vendored tree and the user roots participate now.
        let _env = env_lock();
        let dir = TestDir::new("hydro-stdlib-ignored");
        let lib = dir.path.join("Lib");
        fs::create_dir_all(&lib).expect("create fake CPython Lib");
        fs::write(lib.join("only_there.py"), "VALUE = 1\n").expect("write module");
        let main = dir.write("main.py", "import only_there\n");

        let _stdlib = EnvVar::set(concat!("HYDRO_", "STDLIB"), lib.as_os_str());
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let _extensions = EnvVar::unset("HYDRO_EXTENSION_PATH");
        let _stdlib_dir = EnvVar::unset("HYDRO_STDLIB_DIR");

        let diags = check_file(&main).expect_err(concat!(
            "HYDRO_",
            "STDLIB",
            " must not contribute a root"
        ));
        assert!(
            diags
                .iter()
                .any(|diag| diag.message.contains("module 'only_there' not found")),
            "{diags:?}"
        );
    }

    #[test]
    fn hydro_stdlib_dir_override_resolves_a_module() {
        let _env = env_lock();
        let dir = TestDir::new("hydro-stdlib-dir-override");
        let custom = dir.path.join("custom-stdlib");
        fs::create_dir_all(&custom).expect("create override root");
        fs::write(
            custom.join("custom_mod.py"),
            "VALUE = 5\n\ndef get():\n    return VALUE\n",
        )
        .expect("write custom module");
        let main = dir.write("main.py", "from custom_mod import get\nprint(get())\n");

        let _stdlib_dir = EnvVar::set("HYDRO_STDLIB_DIR", custom.as_os_str());
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");

        let program = program(&main);
        assert!(
            initializer_names(&program).contains(&"custom_mod.<module>"),
            "{program:?}"
        );
        // Dropping the guard restores the previous environment for the
        // following tests.
    }

    #[test]
    fn import_subprocess_links_the_vendored_module() {
        // `subprocess` is served by the vendored CPython source, which
        // imports the native `_posixsubprocess`; the native `subprocess`
        // directory is only an internal fallback, never the provider.
        let dir = TestDir::new("import-subprocess-vendored");
        let main = dir.write("main.py", "import subprocess\nprint(subprocess.PIPE)\n");

        let program = program(&main);
        assert!(
            initializer_names(&program).contains(&"subprocess.<module>"),
            "{program:?}"
        );
    }

    #[test]
    fn entry_dynamic_import_of_a_vendored_module_links_it() {
        // A compiled program carries no stdlib tree: `__import__("shlex")`
        // in the entry script must link the vendored module at build time,
        // exactly like `import shlex`.
        for source in [
            "x = __import__(\"shlex\")\nprint(x.split('a b'))\n",
            "from typing import Any\nx: Any = __import__(\"signal\")\nprint(x.SIGTERM)\n",
        ] {
            let dir = TestDir::new("entry-dynamic-stdlib");
            let main = dir.write("main.py", source);
            let program = program(&main);
            let names = initializer_names(&program);
            let module = if source.contains("shlex") {
                "shlex.<module>"
            } else {
                "signal.<module>"
            };
            assert!(names.contains(&module), "{module} missing: {names:?}");
        }
    }

    #[test]
    fn project_entry_dynamic_import_of_a_vendored_module_links_it() {
        let dir = TestDir::new("project-dynamic-stdlib");
        dir.write(
            "hydro.toml",
            "[project]\nname = \"p\"\nsemantics = \"hydro\"\n[app]\nentry = \"executors.main\"\n",
        );
        dir.write(
            "executors/main.py",
            "from typing import Any\nsignal: Any = __import__(\"signal\")\nprint(signal.SIGTERM)\n",
        );
        let program = compile_project(&dir.path).expect("project compiles");
        let names = initializer_names(&program);
        assert!(names.contains(&"signal.<module>"), "{names:?}");
    }

    #[test]
    fn from_native_package_submodule_calls_the_linked_module() {
        // `from unittest import mock` names a vendored submodule of a native
        // package. The binding must be the linked module value, not a native
        // constant placeholder, so `mock.patch(...)` links the unit's
        // function instead of dispatching an unknown native member.
        let dir = TestDir::new("from-native-submodule");
        let main = dir.write(
            "main.py",
            "from unittest import mock\n\nresult = mock.patch('subprocess._fork_exec')\n",
        );

        let program = program(&main);
        assert!(
            initializer_names(&program).contains(&"unittest.mock.<module>"),
            "the submodule must initialize: {:?}",
            initializer_names(&program)
        );
        let patch = function_id(&program, "unittest.mock.patch");
        let main_fn = program.main_function();
        let mut found = false;
        for stmt in &main_fn.body {
            if let hydro_ir::StmtKind::Assign { value, .. } = &stmt.kind {
                found |= calls_function(value, patch);
            }
        }
        assert!(
            found,
            "mock.patch must link the compiled module's function: {:?}",
            main_fn.body
        );
    }

    #[test]
    fn hydro_stdlib_lib_dynload_is_not_linked_but_extension_path_is() {
        // A CPython-shaped `lib-dynload` named only through the removed
        // CPython `Lib` variable is no longer on the extension search path;
        // `HYDRO_EXTENSION_PATH` is.
        let _env = env_lock();
        let dir = TestDir::new("stdlib-lib-dynload-import");
        let stdlib = dir.path.join("python3.14");
        let dynload = stdlib.join("lib-dynload");
        fs::create_dir_all(&dynload).expect("create lib-dynload");
        fs::write(dynload.join("_probe.abi3.so"), b"").expect("write extension stub");
        let main = dir.write("main.py", "import _probe\n");

        let _stdlib = EnvVar::set(concat!("HYDRO_", "STDLIB"), stdlib.as_os_str());
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let _extensions = EnvVar::unset("HYDRO_EXTENSION_PATH");
        let _stdlib_dir = EnvVar::unset("HYDRO_STDLIB_DIR");

        let diags = check_file(&main).expect_err(concat!(
            "lib-dynload under ",
            "HYDRO_",
            "STDLIB",
            " must be ignored"
        ));
        assert!(
            diags
                .iter()
                .any(|diag| diag.message.contains("module '_probe' not found")),
            "{diags:?}"
        );

        let _extensions = EnvVar::set("HYDRO_EXTENSION_PATH", dynload.as_os_str());
        let program =
            check_file(&main).expect("HYDRO_EXTENSION_PATH must make the extension resolve");
        assert!(
            !program.functions.is_empty(),
            "the entry module must compile"
        );
    }

    // ------------------------------------------------------------------
    // check_file: user modules
    // ------------------------------------------------------------------

    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(test_name: &str) -> TestDir {
            let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "hydro-frontend-modules-{}-{test_name}-{unique}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            TestDir { path }
        }

        fn write(&self, name: &str, source: &str) -> PathBuf {
            let path = self.path.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create source directory");
            }
            fs::write(&path, source).expect("write source");
            path
        }

        /// Creates an empty shared-object stub at `name` (directories
        /// included). The frontend only resolves the path; loading happens at
        /// runtime.
        fn add_extension(&self, name: &str) -> PathBuf {
            let path = self.path.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create extension dir");
            }
            fs::write(&path, b"").expect("write extension stub");
            path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Restores an environment variable when the test finishes.
    struct EnvVar {
        key: &'static str,
        old: Option<std::ffi::OsString>,
    }

    impl EnvVar {
        fn set(key: &'static str, value: &std::ffi::OsStr) -> EnvVar {
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            EnvVar { key, old }
        }

        fn unset(key: &'static str) -> EnvVar {
            let old = std::env::var_os(key);
            std::env::remove_var(key);
            EnvVar { key, old }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// Serializes tests that mutate process-wide import environment variables.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn program(path: &Path) -> Program {
        check_file(path).unwrap_or_else(|diags| panic!("unexpected diagnostics: {diags:?}"))
    }

    fn function_id(program: &Program, name: &str) -> FunctionId {
        program
            .functions
            .iter()
            .position(|function| function.name == name)
            .unwrap_or_else(|| {
                let names: Vec<&str> = program
                    .functions
                    .iter()
                    .map(|function| function.name.as_str())
                    .collect();
                panic!("function '{name}' not found; functions: {names:?}")
            }) as FunctionId
    }

    /// Names of the compiled module bodies in initializer order.
    fn initializer_names(program: &Program) -> Vec<&str> {
        program
            .initializers
            .iter()
            .map(|id| program.functions[*id as usize].name.as_str())
            .collect()
    }

    /// True when `expr` calls `id`, either linked directly or through the
    /// function value used for imported functions.
    fn calls_function(expr: &hydro_ir::Expr, id: FunctionId) -> bool {
        use hydro_ir::{Callee, ExprKind};
        match &expr.kind {
            ExprKind::Call {
                callee: Callee::Function(f),
                ..
            } => *f == id,
            ExprKind::IndirectCall { callee, .. } => {
                matches!(&callee.kind, ExprKind::FunctionRef(f) if *f == id)
            }
            // The keyword-capable call path wraps the same function value.
            ExprKind::CallKw { callee, .. } => {
                matches!(&callee.kind, ExprKind::FunctionRef(f) if *f == id)
            }
            _ => false,
        }
    }

    /// Names stored into the runtime global table by `stmts`, nested blocks
    /// included.
    fn global_set_names(stmts: &[hydro_ir::Stmt]) -> Vec<String> {
        fn walk(stmts: &[hydro_ir::Stmt], out: &mut Vec<String>) {
            use hydro_ir::StmtKind;
            for stmt in stmts {
                match &stmt.kind {
                    StmtKind::GlobalSet { name, .. } => out.push(name.clone()),
                    StmtKind::If {
                        then_body,
                        else_body,
                        ..
                    } => {
                        walk(then_body, out);
                        walk(else_body, out);
                    }
                    StmtKind::While {
                        body, else_body, ..
                    }
                    | StmtKind::ForRange {
                        body, else_body, ..
                    }
                    | StmtKind::ForEach {
                        body, else_body, ..
                    } => {
                        walk(body, out);
                        walk(else_body, out);
                    }
                    StmtKind::Try {
                        body,
                        handlers,
                        else_body,
                        finally_body,
                    } => {
                        walk(body, out);
                        for handler in handlers {
                            walk(&handler.body, out);
                        }
                        walk(else_body, out);
                        walk(finally_body, out);
                    }
                    _ => {}
                }
            }
        }

        let mut names = Vec::new();
        walk(stmts, &mut names);
        names
    }

    /// Returns the callee of a top-level `print(<call>)` statement.
    fn printed_call(program: &Program) -> FunctionId {
        use hydro_ir::{Callee, ExprKind, StmtKind};
        let main = program.main_function();
        for stmt in &main.body {
            if let StmtKind::Expr(expr) = &stmt.kind {
                if let ExprKind::Call { callee, args } = &expr.kind {
                    if matches!(callee, Callee::Builtin(hydro_ir::Builtin::Print)) {
                        if let Some(arg) = args.first() {
                            if let ExprKind::Call {
                                callee: Callee::Function(id),
                                ..
                            } = &arg.kind
                            {
                                return *id;
                            }
                            if let ExprKind::IndirectCall { callee, .. } = &arg.kind {
                                if let ExprKind::FunctionRef(id) = &callee.kind {
                                    return *id;
                                }
                            }
                        }
                    }
                }
            }
        }
        panic!("no print(<direct call>) statement in the entry module");
    }

    #[test]
    fn from_import_binds_the_exported_function() {
        let dir = TestDir::new("from-import");
        dir.write("helper.py", "def add(a, b):\n    return a + b\n");
        let main = dir.write("main.py", "from helper import add\nprint(add(1, 2))\n");
        let program = program(&main);

        let add = function_id(&program, "helper.add");
        assert_eq!(printed_call(&program), add);
        assert_eq!(program.main_function().name, "<module>");
    }

    #[test]
    fn import_alias_and_from_alias_link_direct_calls() {
        let dir = TestDir::new("alias");
        dir.write("helper.py", "def add(a, b):\n    return a + b\n");
        let main = dir.write(
            "main.py",
            "import helper as h\nfrom helper import add as plus\nprint(h.add(1, 2), plus(3, 4))\n",
        );
        let program = program(&main);
        let add = function_id(&program, "helper.add");

        use hydro_ir::{Callee, ExprKind, StmtKind};
        let main_fn = program.main_function();
        let mut calls = Vec::new();
        for stmt in &main_fn.body {
            if let StmtKind::Expr(expr) = &stmt.kind {
                if let ExprKind::Call { callee, args } = &expr.kind {
                    if matches!(callee, Callee::Builtin(hydro_ir::Builtin::Print)) {
                        for arg in args {
                            if calls_function(arg, add) {
                                calls.push(add);
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(calls, vec![add, add]);
    }

    #[test]
    fn nested_imports_are_lowered_in_dependency_order() {
        let dir = TestDir::new("nested");
        dir.write("base.py", "def inc(value):\n    return value + 1\n");
        dir.write(
            "helper.py",
            "from base import inc\n\ndef add(a, b):\n    return inc(a) + b\n",
        );
        let main = dir.write("main.py", "import helper\nprint(helper.add(1, 2))\n");
        let program = program(&main);

        // base was lowered before helper, helper before the entry module.
        let names: Vec<&str> = program
            .functions
            .iter()
            .map(|function| function.name.as_str())
            .collect();
        let base = names.iter().position(|name| *name == "base.inc").unwrap();
        let helper = names.iter().position(|name| *name == "helper.add").unwrap();
        assert!(base < helper);

        let inc = function_id(&program, "base.inc");
        use hydro_ir::{ExprKind, StmtKind};
        let helper_fn = &program.functions[helper];
        let mut found = false;
        for stmt in &helper_fn.body {
            if let StmtKind::Return(Some(expr)) = &stmt.kind {
                if let ExprKind::Bin { lhs, .. } = &expr.kind {
                    found = calls_function(lhs, inc)
                        || matches!(
                            &lhs.kind,
                            ExprKind::IndirectCall { callee, .. }
                                | ExprKind::CallKw { callee, .. }
                                if matches!(
                                    &callee.kind,
                                    ExprKind::GlobalGet { module, name }
                                        if module == "helper" && name == "inc"
                                )
                        );
                }
            }
        }
        assert!(
            found,
            "helper.add must call the imported inc through helper's global table"
        );
    }

    #[test]
    fn diamond_dependencies_load_each_file_once() {
        let dir = TestDir::new("diamond");
        dir.write("base.py", "def value():\n    return 1\n");
        dir.write(
            "left.py",
            "import base\n\ndef left():\n    return base.value()\n",
        );
        dir.write(
            "right.py",
            "import base\n\ndef right():\n    return base.value()\n",
        );
        let main = dir.write(
            "main.py",
            "import left\nimport right\nprint(left.left(), right.right())\n",
        );
        let program = program(&main);

        let module_bodies = program
            .functions
            .iter()
            .filter(|function| function.name == "<module>")
            .count();
        assert_eq!(module_bodies, 1, "only the entry body keeps MODULE_NAME");
        let imported_bodies = program
            .functions
            .iter()
            .filter(|function| function.name.ends_with(".<module>"))
            .count();
        assert_eq!(
            imported_bodies, 3,
            "left, right and the shared base bodies are module-qualified"
        );
        let base_values = program
            .functions
            .iter()
            .filter(|function| function.name == "base.value")
            .count();
        assert_eq!(base_values, 1);
    }

    #[test]
    fn imports_in_module_level_branches_are_linked() {
        // NumPy imports its `_core` package from `if __NUMPY_SETUP__: ...
        // else:`. The branch runs while the module initializes, so the package
        // is a real dependency whose initializer runs before the importer;
        // dropping it produced `ModuleNotFoundError: No module named
        // 'numpy._core'` at runtime. A module absent on this host (a platform
        // branch) stays a deferred runtime import instead of a compile error.
        let dir = TestDir::new("conditional-import");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "SETUP = False\nif SETUP:\n    from . import absent\nelse:\n    from . import core\n    from .core import value\n\ndef exported():\n    return value()\n",
        )
        .expect("write package init");
        fs::write(pkg.join("core.py"), "def value():\n    return 7\n").expect("write core");
        let main = dir.write("main.py", "import pkg\nprint(pkg.exported())\n");
        let program = program(&main);

        // The `else` branch executes at import time: `core` is compiled once
        // and initialized before the package body that imports it.
        let initializer_names: Vec<&str> = program
            .initializers
            .iter()
            .map(|id| program.functions[*id as usize].name.as_str())
            .collect();
        assert_eq!(
            initializer_names,
            ["pkg.core.<module>", "pkg.<module>"],
            "the conditional dependency initializes before its importer"
        );

        // `pkg.exported` re-reads the top-level import binding from the
        // package's global table, so a later monkeypatch is observed.
        use hydro_ir::ExprKind;
        let exported = function_id(&program, "pkg.exported");
        let returned = returned_expression(&program, exported);
        assert!(
            matches!(
                &returned.kind,
                ExprKind::IndirectCall { callee, .. }
                    | ExprKind::CallKw { callee, .. }
                    if matches!(
                        &callee.kind,
                        ExprKind::GlobalGet { module, name }
                            if module == "pkg" && name == "value"
                    )
            ),
            "the else branch must read pkg.value through pkg's global table: {:?}",
            returned.kind
        );

        // The absent branch module never becomes a unit.
        assert!(
            program
                .functions
                .iter()
                .all(|function| !function.name.contains("absent")),
            "a deferred branch module must not be compiled"
        );
    }

    #[test]
    fn star_import_propagates_dynamic_namespace_metadata_between_units() {
        // `dynamicmod` appends nothing to its literal `__all__` but installs
        // names with `globals()[...] = ...`. `middle` star-imports it and
        // `consumer` star-imports `middle`, so the dynamic metadata must
        // propagate across both hops; `consumer` then lowers an unresolved
        // star-imported name to a read of its own global table instead of a
        // compile error.
        let dir = TestDir::new("dynamic-star-metadata");
        dir.write(
            "dynamicmod.py",
            "namespace = globals()\nnamespace['INJECTED'] = 1\n__all__ = []\n",
        );
        dir.write("middle.py", "from dynamicmod import *\n");
        dir.write(
            "consumer.py",
            "from middle import *\n\ndef read():\n    return INJECTED\n",
        );
        let main = dir.write("main.py", "import consumer\nprint(consumer.read())\n");
        let program = program(&main);

        use hydro_ir::ExprKind;
        let read = function_id(&program, "consumer.read");
        assert!(
            matches!(
                &returned_expression(&program, read).kind,
                ExprKind::GlobalGet { module, name }
                    if module == "consumer" && name == "INJECTED"
            ),
            "expected the importer's dynamic global read, got {:?}",
            returned_expression(&program, read).kind
        );
    }

    #[test]
    fn star_imported_extension_metadata_reaches_importers_between_units() {
        // `umath.py` is `from ._multiarray_umath import *`; the extension
        // path is not in its static export table. `numeric.py` imports a
        // missing umath member directly and star-imports umath; `main.py`
        // then imports `NAN` from numeric, which numeric only has through the
        // inherited extension star. Every hop requires the lowerer metadata to
        // travel through the loader-sized UserModule table (a missing fallback
        // is a compile diagnostic).
        let dir = TestDir::new("extension-star-metadata");
        dir.add_extension("_multiarray_umath.abi3.so");
        dir.write("umath.py", "from _multiarray_umath import *\n");
        dir.write(
            "numeric.py",
            "from umath import PINF\nfrom umath import *\nvalue = NAN\n",
        );
        let main = dir.write("main.py", "from numeric import NAN\nprint(NAN)\n");
        let program = program(&main);
        assert!(
            program
                .functions
                .iter()
                .any(|function| function.name == "numeric.<module>"),
            "numeric must compile against the propagated extension namespace"
        );
    }

    #[test]
    fn circular_imports_bind_late_and_initialize_each_unit_once() {
        // `a` imports `b` eagerly and `b` imports back from `a`. CPython
        // exposes the partially initialized `a` to `b`; Hydro records that
        // back edge as late binding, compiles each file once and runs exactly
        // one initializer per module, `b` before `a` because `b` finishes
        // loading first.
        let dir = TestDir::new("cycle");
        dir.write("a.py", "from b import g\n\ndef f():\n    return g()\n");
        dir.write("b.py", "from a import f\n\ndef g():\n    return f()\n");
        let main = dir.write("main.py", "import a\nprint(a.f())\n");
        let program = program(&main);

        // Each unit is compiled exactly once.
        for name in ["a.f", "b.g"] {
            assert_eq!(
                program
                    .functions
                    .iter()
                    .filter(|function| function.name == name)
                    .count(),
                1,
                "{name} must be compiled once"
            );
        }
        let initializer_names: Vec<&str> = program
            .initializers
            .iter()
            .map(|id| program.functions[*id as usize].name.as_str())
            .collect();
        assert_eq!(
            initializer_names,
            ["b.<module>", "a.<module>"],
            "one initializer per module, dependency side first"
        );

        // `b` reads the still-initializing `a.f` through the global table.
        use hydro_ir::ExprKind;
        let g = function_id(&program, "b.g");
        let (ExprKind::IndirectCall { callee, .. } | ExprKind::CallKw { callee, .. }) =
            &returned_expression(&program, g).kind
        else {
            panic!(
                "b.g must call the late-bound a.f, got {:?}",
                returned_expression(&program, g).kind
            );
        };
        assert!(
            matches!(
                &callee.kind,
                ExprKind::GlobalGet { module, name } if module == "a" && name == "f"
            ),
            "the cycle back edge must read a.f late: {:?}",
            callee.kind
        );

        // The eager edge `a` -> `b` still initializes `b` before `a` runs its
        // body, but the top-level import binding now also re-reads `a`'s
        // global table at call time, so a later monkeypatch of `a.g` is
        // observed.
        let f = function_id(&program, "a.f");
        let (ExprKind::IndirectCall { callee, .. } | ExprKind::CallKw { callee, .. }) =
            &returned_expression(&program, f).kind
        else {
            panic!(
                "a.f must call the imported b.g through the global table, got {:?}",
                returned_expression(&program, f).kind
            );
        };
        assert!(
            matches!(
                &callee.kind,
                ExprKind::GlobalGet { module, name } if module == "a" && name == "g"
            ),
            "the eager edge must read a.g through a's global table: {:?}",
            callee.kind
        );
    }

    #[test]
    fn star_reexports_extend_the_effective_all() {
        // `base` defines `value`; `middle` star-imports it and declares a
        // literal `__all__` of its own. NumPy extends `__all__` at runtime
        // with `extend_all(...)`; the loader must mirror that union, or every
        // re-exported name disappears from the importer's namespace.
        let dir = TestDir::new("effective-all");
        dir.write(
            "base.py",
            "__all__ = ['value']\n\ndef value():\n    return 7\n",
        );
        dir.write(
            "middle.py",
            "from base import *\n\n__all__ = ['local']\n\ndef local():\n    return 1\n",
        );
        let main = dir.write("main.py", "from middle import *\nvalue()\nlocal()\n");
        let program = program(&main);

        let value = function_id(&program, "base.value");
        assert!(
            program.main_function().body.iter().any(|stmt| {
                matches!(
                    &stmt.kind,
                    hydro_ir::StmtKind::Expr(expr) if calls_function(expr, value)
                )
            }),
            "middle must re-export base.value through its effective __all__"
        );
    }

    #[test]
    fn missing_modules_are_diagnosed_at_the_import() {
        let dir = TestDir::new("missing");
        let main = dir.write("main.py", "import nowhere\n");
        let diags = check_file(&main).expect_err("missing module must fail");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(diags[0].message.contains("module 'nowhere' not found"));
        assert!(diags[0].file.ends_with("main.py"));
        assert_eq!(diags[0].line, 1);
    }

    #[test]
    fn importing_a_non_function_is_diagnosed() {
        let dir = TestDir::new("non-function");
        dir.write("helper.py", "def add(a, b):\n    return a + b\n");
        let main = dir.write("main.py", "from helper import missing\n");
        let diags = check_file(&main).expect_err("missing export must fail");
        assert!(
            diags.iter().any(|diag| diag
                .message
                .contains("does not export a function named 'missing'")),
            "{diags:?}"
        );
    }

    #[test]
    fn class_and_constant_exports_are_linked_through_the_global_store() {
        let dir = TestDir::new("class-export");
        dir.write("helper.py", "class C:\n    pass\n\nVALUE = 41\n");
        let main = dir.write(
            "main.py",
            "from helper import C, VALUE\n\ndef make():\n    return C()\n\ndef get():\n    return VALUE\n\nprint(VALUE)\n",
        );
        let program = program(&main);

        // The imported module body mirrors both exported names.
        assert_eq!(program.initializers.len(), 1);
        let helper = &program.functions[program.initializers[0] as usize];
        assert_eq!(helper.name, "helper.<module>");
        let mut class_mirrored = false;
        let mut value_mirrored = false;
        for stmt in &helper.body {
            if let hydro_ir::StmtKind::GlobalSet { name, .. } = &stmt.kind {
                class_mirrored |= name == "C";
                value_mirrored |= name == "VALUE";
            }
        }
        assert!(
            class_mirrored,
            "class C must be mirrored into the global store"
        );
        assert!(
            value_mirrored,
            "VALUE must be mirrored into the global store"
        );

        use hydro_ir::{Callee, ExprKind, StmtKind};
        let make = program.function(function_id(&program, "make"));
        let make_return = make
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Return(Some(expr)) => Some(expr),
                _ => None,
            })
            .expect("make must return");
        let callee = match &make_return.kind {
            ExprKind::IndirectCall { callee, .. } | ExprKind::CallKw { callee, .. } => callee,
            other => panic!("expected a class call, got {other:?}"),
        };
        assert!(matches!(
            &callee.kind,
            ExprKind::GlobalGet { module, name } if module == "helper" && name == "C"
        ));

        let get = program.function(function_id(&program, "get"));
        let get_return = get
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Return(Some(expr)) => Some(expr),
                _ => None,
            })
            .expect("get must return");
        assert!(matches!(
            &get_return.kind,
            ExprKind::GlobalGet { module, name } if module == "helper" && name == "VALUE"
        ));

        // `print(VALUE)` in the entry body reads the imported global too.
        let entry = program.main_function();
        let mut found = false;
        for stmt in &entry.body {
            if let StmtKind::Expr(expr) = &stmt.kind {
                if let ExprKind::Call { callee, args } = &expr.kind {
                    if matches!(callee, Callee::Builtin(hydro_ir::Builtin::Print)) {
                        found |= matches!(
                            args.first().map(|arg| &arg.kind),
                            Some(ExprKind::GlobalGet { module, name })
                                if module == "helper" && name == "VALUE"
                        );
                    }
                }
            }
        }
        assert!(found, "the entry module must read helper.VALUE");
    }

    /// Value stored into the runtime global table by the initializer of
    /// `module` for `name`.
    fn initializer_global(program: &Program, module: &str, name: &str) -> hydro_ir::Expr {
        use hydro_ir::StmtKind;
        let function = function_id(program, &format!("{module}.<module>"));
        program.functions[function as usize]
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::GlobalSet {
                    name: stored,
                    value,
                    ..
                } if stored == name => Some(value.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{module} must publish the `{name}` global"))
    }

    /// Follows a mirrored global's value when it merely reads the local that
    /// produced it, returning the expression assigned to that local.
    fn resolved_initializer(
        program: &Program,
        module: &str,
        expr: hydro_ir::Expr,
    ) -> hydro_ir::Expr {
        use hydro_ir::{ExprKind, StmtKind};
        let local = match &expr.kind {
            ExprKind::Local(local) => Some(*local),
            _ => None,
        };
        let Some(local) = local else {
            return expr;
        };
        let function = function_id(program, &format!("{module}.<module>"));
        program.functions[function as usize]
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Assign { target, value } if *target == local => Some(value.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{module} must assign its mirrored local {local:?}"))
    }

    /// The `(name, origin, is_package)` arguments of a unit's `__spec__`
    /// binding.
    fn module_spec_arguments(program: &Program, module: &str) -> (String, String, bool) {
        use hydro_ir::{Const, ExprKind};
        let spec = resolved_initializer(
            program,
            module,
            initializer_global(program, module, "__spec__"),
        );
        let ExprKind::ModuleCall {
            module: native,
            function,
            args,
            ..
        } = &spec.kind
        else {
            panic!(
                "{module}.__spec__ must be built by ModuleSpec machinery: {:?}",
                spec.kind
            );
        };
        assert_eq!(native, "importlib.machinery");
        assert_eq!(function, "_module_spec");
        let constant = |index: usize| match &args[index].kind {
            ExprKind::Const(value) => value,
            other => panic!("spec argument {index} must be constant: {other:?}"),
        };
        let name = match constant(0) {
            Const::Str(name) => name.clone(),
            other => panic!("spec name must be a str: {other:?}"),
        };
        let origin = match constant(1) {
            Const::Str(origin) => origin.clone(),
            other => panic!("spec origin must be a str: {other:?}"),
        };
        let is_package = match constant(2) {
            Const::Bool(value) => *value,
            other => panic!("spec package flag must be a bool: {other:?}"),
        };
        (name, origin, is_package)
    }

    /// Asserts `module.__loader__` is read from the same `__spec__` object, so
    /// the CPython identity `__loader__ is __spec__.loader` holds.
    fn assert_loader_is_spec_loader(program: &Program, module: &str) {
        use hydro_ir::ExprKind;
        let loader = resolved_initializer(
            program,
            module,
            initializer_global(program, module, "__loader__"),
        );
        let ExprKind::GetAttr { object, name } = &loader.kind else {
            panic!(
                "{module}.__loader__ must come from the spec: {:?}",
                loader.kind
            );
        };
        assert_eq!(name, "loader");
        let ExprKind::Local(local) = &object.kind else {
            panic!(
                "__loader__ must read the `__spec__` local: {:?}",
                object.kind
            );
        };
        let function = function_id(program, &format!("{module}.<module>"));
        assert_eq!(
            program.functions[function as usize].local(*local).name,
            "__spec__"
        );
    }

    #[test]
    fn package_init_publishes_spec_metadata() {
        let dir = TestDir::new("spec-package");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "VALUE = 1\n").expect("write package init");
        let main = dir.write("main.py", "import pkg\nprint(pkg.VALUE)\n");
        let program = program(&main);

        let (name, origin, is_package) = module_spec_arguments(&program, "pkg");
        assert_eq!(name, "pkg");
        assert!(
            Path::new(&origin).ends_with(Path::new("pkg").join("__init__.py")),
            "unexpected origin: {origin}"
        );
        assert!(is_package, "a package __init__.py is its own package");

        // `__package__` is the spec's parent (the package itself) and
        // `__file__` is the spec's origin.
        let package = resolved_initializer(
            &program,
            "pkg",
            initializer_global(&program, "pkg", "__package__"),
        );
        assert!(
            matches!(
                &package.kind,
                hydro_ir::ExprKind::Const(hydro_ir::Const::Str(value)) if value.as_str() == "pkg"
            ),
            "{:?}",
            package.kind
        );
        let file = resolved_initializer(
            &program,
            "pkg",
            initializer_global(&program, "pkg", "__file__"),
        );
        assert!(
            matches!(
                &file.kind,
                hydro_ir::ExprKind::Const(hydro_ir::Const::Str(value)) if value == &origin
            ),
            "{:?}",
            file.kind
        );
        assert_loader_is_spec_loader(&program, "pkg");
    }

    #[test]
    fn submodule_publishes_parent_package_metadata() {
        let dir = TestDir::new("spec-submodule");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "").expect("write package init");
        fs::write(pkg.join("mod.py"), "VALUE = 2\n").expect("write submodule");
        let main = dir.write("main.py", "import pkg.mod\nprint(pkg.mod.VALUE)\n");
        let program = program(&main);

        let (name, origin, is_package) = module_spec_arguments(&program, "pkg.mod");
        assert_eq!(name, "pkg.mod");
        assert!(
            Path::new(&origin).ends_with(Path::new("pkg").join("mod.py")),
            "unexpected origin: {origin}"
        );
        assert!(!is_package, "a plain module is not a package");

        let package = resolved_initializer(
            &program,
            "pkg.mod",
            initializer_global(&program, "pkg.mod", "__package__"),
        );
        assert!(
            matches!(
                &package.kind,
                hydro_ir::ExprKind::Const(hydro_ir::Const::Str(value)) if value.as_str() == "pkg"
            ),
            "{:?}",
            package.kind
        );
        assert_loader_is_spec_loader(&program, "pkg.mod");
    }

    #[test]
    fn top_level_module_publishes_empty_package() {
        let dir = TestDir::new("spec-top-level");
        dir.write("top.py", "VALUE = 3\n");
        let main = dir.write("main.py", "import top\nprint(top.VALUE)\n");
        let program = program(&main);

        let (name, origin, is_package) = module_spec_arguments(&program, "top");
        assert_eq!(name, "top");
        assert!(
            Path::new(&origin).ends_with("top.py"),
            "unexpected origin: {origin}"
        );
        assert!(!is_package, "a top-level module is not a package");

        // CPython gives a top-level module an empty `__package__` (its
        // `ModuleSpec.parent` is the empty string).
        let package = resolved_initializer(
            &program,
            "top",
            initializer_global(&program, "top", "__package__"),
        );
        assert!(
            matches!(
                &package.kind,
                hydro_ir::ExprKind::Const(hydro_ir::Const::Str(value)) if value.is_empty()
            ),
            "{:?}",
            package.kind
        );
        assert_loader_is_spec_loader(&program, "top");
    }

    #[test]
    fn imported_module_bodies_run_once_as_initializers() {
        let dir = TestDir::new("side-effect");
        dir.write(
            "helper.py",
            "def add(a, b):\n    return a + b\n\nprint(add(1, 2))\n",
        );
        let main = dir.write("main.py", "import helper\nprint(helper.add(1, 2))\n");
        let program = program(&main);

        assert_eq!(
            program.initializers.len(),
            1,
            "each imported module body runs once"
        );
        let initializer = program.initializers[0];
        assert_ne!(
            initializer, program.main,
            "the entry body is not an initializer"
        );
        assert_eq!(
            program.functions[initializer as usize].name,
            "helper.<module>"
        );
        use hydro_ir::{Callee, ExprKind, StmtKind};
        let side_effect = program.functions[initializer as usize]
            .body
            .iter()
            .any(|stmt| {
                matches!(
                    &stmt.kind,
                    StmtKind::Expr(expr)
                        if matches!(&expr.kind, ExprKind::Call {
                            callee: Callee::Builtin(hydro_ir::Builtin::Print),
                            ..
                        })
                )
            });
        assert!(side_effect, "the imported print(...) must be compiled");
    }

    #[test]
    fn package_submodules_and_relative_imports_link() {
        let dir = TestDir::new("package");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "VALUE = 7\n").expect("write package init");
        fs::write(
            pkg.join("sub.py"),
            "from . import VALUE\n\ndef value():\n    return VALUE\n",
        )
        .expect("write submodule");
        let main = dir.write(
            "main.py",
            "import pkg.sub\nfrom pkg import sub\nfrom pkg.sub import value\nprint(sub.value(), value(), pkg.sub.value())\n",
        );
        let program = program(&main);

        let value = function_id(&program, "pkg.sub.value");
        use hydro_ir::{ExprKind, StmtKind};
        let function = program.function(value);
        let returned = function
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Return(Some(expr)) => Some(expr),
                _ => None,
            })
            .expect("pkg.sub.value must return");
        // The package member is copied into the submodule's globals at import
        // time and re-read there, so monkeypatching `pkg.sub.VALUE` is
        // observed.
        assert!(matches!(
            &returned.kind,
            ExprKind::GlobalGet { module, name } if module == "pkg.sub" && name == "VALUE"
        ));

        // Both `sub.value()` and the imported `value()` link directly.
        let mut calls = 0;
        for stmt in &program.main_function().body {
            if let StmtKind::Expr(expr) = &stmt.kind {
                if let ExprKind::Call { callee, args } = &expr.kind {
                    if matches!(callee, hydro_ir::Callee::Builtin(hydro_ir::Builtin::Print)) {
                        for arg in args {
                            if calls_function(arg, value) {
                                calls += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(calls, 3, "all spellings must call pkg.sub.value");

        assert_eq!(
            program.initializers.len(),
            2,
            "pkg and pkg.sub bodies run before the entry"
        );
        assert!(program.initializers[0] < program.initializers[1]);
        assert!(program.initializers[1] < program.main);
    }

    #[test]
    fn relative_module_imports_resolve_against_the_package() {
        let dir = TestDir::new("relative");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "").expect("write package init");
        fs::write(pkg.join("sub.py"), "def value():\n    return 1\n").expect("write submodule");
        fs::write(
            pkg.join("helper.py"),
            "from . import sub\nfrom .sub import value\n\ndef call():\n    return value()\n\ndef call_sub():\n    return sub.value()\n",
        )
        .expect("write helper");
        let main = dir.write(
            "main.py",
            "from pkg.helper import call, call_sub\nprint(call(), call_sub())\n",
        );
        let program = program(&main);

        let call = function_id(&program, "pkg.helper.call");
        assert_eq!(printed_call(&program), call);
        let value = function_id(&program, "pkg.sub.value");
        use hydro_ir::{ExprKind, StmtKind};
        for name in ["pkg.helper.call", "pkg.helper.call_sub"] {
            let function = program.function(function_id(&program, name));
            let returned = function
                .body
                .iter()
                .find_map(|stmt| match &stmt.kind {
                    StmtKind::Return(Some(expr)) => Some(expr),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{name} must return"));
            let calls_value = calls_function(returned, value)
                || matches!(
                    &returned.kind,
                    ExprKind::IndirectCall { callee, .. } | ExprKind::CallKw { callee, .. }
                        if matches!(
                            &callee.kind,
                            ExprKind::GlobalGet { module, name }
                                if module == "pkg.helper" && name == "value"
                        )
                );
            assert!(
                calls_value,
                "{name} must call pkg.sub.value, got {:?}",
                returned.kind
            );
        }
    }

    #[test]
    fn site_packages_root_resolves_modules_without_sibling_files() {
        let _env = env_lock();
        let dir = TestDir::new("site-packages");
        let site = dir.path.join("site-packages");
        let project = dir.path.join("project");
        fs::create_dir_all(site.join("pkg")).expect("create site package");
        fs::create_dir_all(&project).expect("create project");
        fs::write(site.join("pkg").join("__init__.py"), "VALUE = 3\n").expect("write package init");
        fs::write(
            site.join("pkg").join("mod.py"),
            "from . import VALUE\n\ndef get():\n    return VALUE\n",
        )
        .expect("write module");
        let main = project.join("main.py");
        fs::write(&main, "from pkg.mod import get\nprint(get())\n").expect("write entry");

        let roots = module_search_roots_from(
            &project,
            &project,
            Some(site.as_os_str()),
            None,
            None,
            None,
            None,
        );
        assert_eq!(roots, vec![project.clone(), site.clone()]);

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);
        let get = function_id(&program, "pkg.mod.get");
        assert_eq!(printed_call(&program), get);
        assert_eq!(
            program.initializers.len(),
            2,
            "pkg and pkg.mod bodies run before the entry"
        );
    }

    #[test]
    fn the_project_venv_is_searched_without_activation() {
        let _env = env_lock();
        let _venv = EnvVar::unset("VIRTUAL_ENV");
        let _conda = EnvVar::unset("CONDA_PREFIX");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let dir = TestDir::new("project-venv");
        let project = dir.path.join("project");
        let nested = project.join("composables");
        let site = project
            .join(".venv")
            .join("lib")
            .join("python3.14")
            .join("site-packages");
        fs::create_dir_all(&site).expect("create site-packages");
        fs::create_dir_all(&nested).expect("create nested dir");
        fs::write(
            project.join(".venv").join("pyvenv.cfg"),
            "home = /usr/bin\n",
        )
        .expect("cfg");
        fs::write(site.join("venvpkg.py"), "VALUE = 1\n").expect("write package");

        let found = nearest_project_venv(&nested).expect("the venv above the importer is found");
        assert_eq!(found, fs::canonicalize(project.join(".venv")).unwrap());
        let roots = module_search_roots(&nested, &project);
        assert!(
            roots.iter().any(|root| root == &site),
            "the venv's site-packages must be on the path: {roots:?}"
        );
        // A directory without pyvenv.cfg is not a virtual environment.
        let plain = dir.path.join("plain");
        fs::create_dir_all(
            plain
                .join(".venv")
                .join("lib")
                .join("python3.14")
                .join("site-packages"),
        )
        .unwrap();
        assert!(nearest_project_venv(&plain).is_none());
    }

    #[test]
    fn pythonpath_precedes_the_vendored_stdlib_root() {
        let _env = env_lock();
        let dir = TestDir::new("pythonpath-before-vendored");
        let project = dir.path.join("project");
        let pythonpath = dir.path.join("pythonpath");
        fs::create_dir_all(&project).expect("create project");
        fs::create_dir_all(&pythonpath).expect("create pythonpath");
        fs::write(
            pythonpath.join("pp_mod.py"),
            "def value():\n    return 41\n",
        )
        .expect("write pythonpath module");

        let bundled = bundled_stdlib_root().expect("the vendored stdlib root is discoverable");
        let roots = module_search_roots_from(
            &project,
            &project,
            None,
            Some(pythonpath.as_os_str()),
            None,
            None,
            Some(&bundled),
        );
        assert_eq!(
            roots,
            vec![project.clone(), pythonpath.clone(), bundled.clone()],
            "PYTHONPATH modules keep precedence over the vendored standard library"
        );

        let chain = resolve_module(&roots, "pp_mod").expect("pythonpath module must resolve");
        assert_eq!(
            chain.last().expect("chain").path,
            pythonpath.join("pp_mod.py")
        );

        let chain = resolve_module(&roots, "colorsys").expect("vendored module must resolve");
        assert_eq!(
            chain.last().expect("chain").path,
            bundled.join("colorsys.py"),
            "modules absent from PYTHONPATH fall through to the vendored root"
        );
    }

    #[test]
    fn missing_modules_keep_the_same_diagnostic() {
        let _env = env_lock();
        let dir = TestDir::new("missing-module");
        let main = dir.write("main.py", "import nowhere\n");
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let diags = check_file(&main).expect_err("missing module must fail");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "module 'nowhere' not found: not supported on the import search path"
        );
        assert_eq!(
            diags[0].help.as_deref(),
            Some("expected a module file on the import search path")
        );
    }

    #[test]
    fn entry_module_can_be_imported_by_a_dependency() {
        // `rlcompleter` imports `__main__`; the entry module is a runtime
        // value, so the loader must not look for a `__main__.py` on the
        // import search path.
        let dir = TestDir::new("entry-module-import");
        dir.write(
            "helper.py",
            "import __main__\nnamespace = __main__.__dict__\nfrom __main__ import value\n",
        );
        let main = dir.write("main.py", "import helper\nvalue = 1\n");
        let program = check_file(&main).expect("__main__ is a known runtime module");
        let names: Vec<&str> = program
            .functions
            .iter()
            .map(|function| function.name.as_str())
            .collect();
        assert!(names.contains(&"helper.<module>"), "{names:?}");
    }

    #[test]
    fn enum_resolves_from_the_vendored_root() {
        let _env = env_lock();
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let bundled = bundled_stdlib_root().expect("the vendored stdlib root is discoverable");
        assert!(
            bundled.join("enum.py").is_file(),
            "enum.py must be vendored in {bundled:?}"
        );

        let dir = TestDir::new("bundled-enum-resolver");
        let project = dir.path.join("project");
        fs::create_dir_all(&project).expect("create project");
        let roots =
            module_search_roots_from(&project, &project, None, None, None, None, Some(&bundled));
        assert_eq!(roots.last(), Some(&bundled));
        let chain = resolve_module(&roots, "enum").expect("enum must resolve");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].path, bundled.join("enum.py"));
        assert!(!chain[0].namespace, "enum must be a real module");
    }

    #[test]
    fn project_modules_shadow_the_vendored_stdlib() {
        // The importing file's directory and the package root precede the
        // vendored standard library, so a project-local `enum.py` wins even
        // though the vendored root also provides one.
        let _env = env_lock();
        let dir = TestDir::new("project-shadows-vendored");
        let project = dir.path.join("project");
        fs::create_dir_all(&project).expect("create project");
        fs::write(project.join("enum.py"), "VALUE = 7\n").expect("write project enum");
        let main = project.join("main.py");
        fs::write(&main, "import enum\nprint(enum.VALUE)\n").expect("write entry");

        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let bundled = bundled_stdlib_root().expect("the vendored stdlib root is discoverable");
        let roots =
            module_search_roots_from(&project, &project, None, None, None, None, Some(&bundled));
        assert_eq!(
            roots,
            vec![project.clone(), bundled.clone()],
            "the project root precedes the vendored standard library"
        );
        let chain = resolve_module(&roots, "enum").expect("enum must resolve");
        assert_eq!(chain[0].path, project.join("enum.py"));
    }

    #[test]
    fn http_cookies_resolves_from_the_vendored_root() {
        // `http` is a native package with no directory of its own, so
        // `http.cookies` cannot come from the ordinary `root/http/cookies.py`
        // chain. The loader links the vendored child as a compiled unit while
        // the native parent stays authoritative, and no native `http.cookies`
        // spec may shadow the source.
        assert!(
            hydro_ir::stdlib::module("http.cookies").is_none(),
            "a native spec would shadow the vendored source module"
        );
        let _env = env_lock();
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let bundled = bundled_stdlib_root().expect("the vendored stdlib root is discoverable");
        assert_eq!(
            bundled.file_name().and_then(|name| name.to_str()),
            Some("py"),
            "the vendored standard library is `<repo>/stdlib/py`, got {bundled:?}"
        );
        assert_eq!(
            bundled
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str()),
            Some("stdlib"),
            "the vendored standard library is `<repo>/stdlib/py`, got {bundled:?}"
        );

        let chain = resolve_module(&[], "http.cookies").expect("http.cookies must resolve");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].path, bundled.join("http").join("cookies.py"));
        assert_eq!(chain[0].package, "http");
        assert!(!chain[0].namespace);

        let dir = TestDir::new("http-cookies-source");
        let main = dir.write(
            "main.py",
            "from http import cookies\nprint(cookies.SimpleCookie().value)\n",
        );
        let program = program(&main);
        let names = initializer_names(&program);
        assert!(names.contains(&"http.cookies.<module>"), "{names:?}");
    }

    #[test]
    fn vendored_enum_compiles_a_subclass_and_member_access() {
        let _env = env_lock();
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let dir = TestDir::new("bundled-enum-compile");
        let main = dir.write(
            "main.py",
            "from enum import Enum, auto\n\
             \n\
             class DisplayModes(Enum):\n    stdout = auto()\n    stderr = auto()\n\
             \n\
             def mode():\n    return DisplayModes.stdout\n\
             \n\
             RESULT = mode()\n",
        );
        let program = program(&main);

        // The vendored module body is linked as an initializer, so `Enum`,
        // `auto` and the metaclass machinery exist at runtime.
        assert_eq!(program.initializers.len(), 1, "{program:?}");
        let initializer = program.functions[program.initializers[0] as usize]
            .name
            .as_str();
        assert_eq!(initializer, "enum.<module>");

        use hydro_ir::{ExprKind, StmtKind};
        let mode = program.function(function_id(&program, "mode"));
        let returned = mode
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Return(Some(expr)) => Some(expr),
                _ => None,
            })
            .expect("mode must return the member");
        assert!(
            matches!(&returned.kind, ExprKind::GetAttr { name, .. } if name == "stdout"),
            "member access must stay a class attribute read: {returned:?}"
        );
    }

    // ------------------------------------------------------------------
    // T013: the vendored standard library is the only stdlib source
    // ------------------------------------------------------------------

    /// `(name, layer)` pairs from the CPython compatibility report.
    ///
    /// The report is pretty-printed one field per line and every module
    /// object writes `"name"` before `"layer"`, so a line scan is enough and
    /// no JSON dependency is needed.
    fn benchmark_modules() -> Vec<(String, String)> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("benchmarks")
            .join("compat")
            .join("latest.json");
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        fn field(line: &str, key: &str) -> Option<String> {
            let prefix = format!("\"{key}\": \"");
            let rest = line.trim().strip_prefix(&prefix)?;
            rest.strip_suffix("\",").map(str::to_string)
        }
        let mut modules = Vec::new();
        let mut name: Option<String> = None;
        for line in text.lines() {
            if let Some(value) = field(line, "name") {
                name = Some(value);
            } else if let Some(layer) = field(line, "layer") {
                if let Some(name) = name.take() {
                    modules.push((name, layer));
                }
            }
        }
        modules
    }

    /// Path of a vendored module: `<root>/<name>.py` or
    /// `<root>/<name>/__init__.py`.
    fn vendored_module_path(root: &Path, name: &str) -> Option<PathBuf> {
        let module = root.join(format!("{name}.py"));
        if module.is_file() {
            return Some(module);
        }
        let package = root.join(name).join("__init__.py");
        package.is_file().then_some(package)
    }

    #[test]
    fn every_pure_stdlib_module_is_vendored() {
        let root = bundled_stdlib_root().expect("the vendored stdlib root is discoverable");
        let modules = benchmark_modules();
        let pure: Vec<String> = modules
            .iter()
            .filter(|(_, layer)| layer == "pure")
            .map(|(name, _)| name.clone())
            .collect();
        assert!(!pure.is_empty(), "the compat report lists no pure module");
        for name in &pure {
            assert!(
                vendored_module_path(&root, name).is_some(),
                "pure stdlib module '{name}' must be vendored under {}",
                root.display()
            );
        }

        // CPython freezes or statically links some modules whose
        // implementation is still a `Lib/*.py` source file. Hydro compiles
        // those sources, so a host that freezes them must not make their
        // resolution host-dependent.
        for name in ["_sitebuiltins", "genericpath"] {
            assert!(
                vendored_module_path(&root, name).is_some(),
                "frozen-source stdlib module '{name}' must be vendored under {}",
                root.display()
            );
        }

        // Every native spec that the report classifies as pure must have its
        // source in the vendored tree too.
        let pure: HashSet<&str> = pure.iter().map(String::as_str).collect();
        for spec in hydro_ir::stdlib::MODULES {
            if pure.contains(spec.name) {
                assert!(
                    vendored_module_path(&root, spec.name).is_some(),
                    "native module '{}' must still be vendored under {}",
                    spec.name,
                    root.display()
                );
            }
        }
    }

    #[test]
    fn resolved_stdlib_modules_live_in_the_vendored_tree() {
        let _env = env_lock();
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let _venv = EnvVar::unset("VIRTUAL_ENV");
        let _conda = EnvVar::unset("CONDA_PREFIX");
        let _stdlib_dir = EnvVar::unset("HYDRO_STDLIB_DIR");

        let root = bundled_stdlib_root().expect("the vendored stdlib root is discoverable");
        let root = fs::canonicalize(&root).unwrap_or(root);
        let dir = TestDir::new("vendored-resolution");
        let roots = module_search_roots(&dir.path, &dir.path);
        assert_eq!(roots.last(), Some(&root));

        let forbidden = [".hydro/", "lib-dynload", "/usr/lib/python", "site-packages"];
        for (name, layer) in benchmark_modules() {
            if layer != "pure" {
                continue;
            }
            assert!(
                vendored_module_path(&root, &name).is_some(),
                "pure stdlib module '{name}' must be vendored under {}",
                root.display()
            );
            if hydro_ir::stdlib::module(&name).is_some() {
                // Native modules are served by their spec; the vendored source
                // is only kept for source-level compatibility.
                continue;
            }
            let chain = resolve_module(&roots, &name)
                .unwrap_or_else(|| panic!("pure stdlib module '{name}' must resolve"));
            let resolved = chain.last().expect("resolved module chain");
            assert!(
                resolved.path.starts_with(&root),
                "'{name}' resolved outside the vendored tree: {:?}",
                resolved.path
            );
            for module in &chain {
                let path = module.path.to_string_lossy();
                for fragment in forbidden {
                    assert!(
                        !path.contains(fragment),
                        "'{name}' resolved through a removed CPython root: {path}"
                    );
                }
            }
        }
    }

    #[test]
    fn extension_search_paths_exclude_cpython_installations() {
        let _env = env_lock();
        let _extensions = EnvVar::unset("HYDRO_EXTENSION_PATH");
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let _venv = EnvVar::unset("VIRTUAL_ENV");
        let _conda = EnvVar::unset("CONDA_PREFIX");

        assert!(
            lower::extension_search_paths().is_empty(),
            "no environment root means no extension directories"
        );

        let dir = TestDir::new("extension-no-cpython");
        let stdlib = dir.path.join("python3.14");
        let dynload = stdlib.join("lib-dynload");
        fs::create_dir_all(&dynload).expect("create lib-dynload");
        fs::write(dynload.join("_x.so"), b"").expect("write extension stub");
        let _stdlib = EnvVar::set(concat!("HYDRO_", "STDLIB"), stdlib.as_os_str());

        assert!(
            lower::extension_search_paths().is_empty(),
            concat!(
                "HYDRO_",
                "STDLIB",
                " and host CPython directories must not widen the search path"
            )
        );
    }

    #[test]
    fn namespace_package_segments_resolve_without_an_initializer() {
        let dir = TestDir::new("namespace");
        fs::create_dir_all(dir.path.join("ns_pkg")).expect("create namespace package");
        fs::write(
            dir.path.join("ns_pkg").join("mod.py"),
            "def value():\n    return 3\n",
        )
        .expect("write module");
        let main = dir.write("main.py", "from ns_pkg.mod import value\nprint(value())\n");
        let namespace_program = program(&main);
        let value = function_id(&namespace_program, "ns_pkg.mod.value");
        assert_eq!(printed_call(&namespace_program), value);
        assert_eq!(
            namespace_program.initializers.len(),
            1,
            "only the real module body runs; the namespace package has none"
        );
        assert_eq!(
            namespace_program.functions[namespace_program.initializers[0] as usize].name,
            "ns_pkg.mod.<module>"
        );
        assert!(
            !namespace_program
                .functions
                .iter()
                .any(|function| function.name == "ns_pkg.<module>"),
            "a namespace package must not emit an initializer"
        );

        // Importing the final namespace package itself succeeds and links
        // nothing.
        let main = dir.write("main_ns.py", "import ns_pkg\nprint(1)\n");
        let namespace_program = program(&main);
        assert!(
            namespace_program.initializers.is_empty(),
            "namespace packages have no body"
        );
    }

    #[test]
    fn native_star_import_binds_spec_functions_and_constants() {
        let dir = TestDir::new("star-native");
        let main = dir.write(
            "main.py",
            "from math import *\nx = sqrt(9)\ny = pi\nprint(x)\n",
        );
        let program = program(&main);
        use hydro_ir::{ExprKind, StmtKind};
        let entry = program.main_function();
        let mut sqrt_bound = false;
        let mut pi_bound = false;
        for stmt in &entry.body {
            let StmtKind::Assign { target, value } = &stmt.kind else {
                continue;
            };
            match entry.local(*target).name.as_str() {
                "x" => {
                    sqrt_bound = matches!(
                        &value.kind,
                        ExprKind::ModuleCall { module, function, .. }
                            if module == "math" && function == "sqrt"
                    );
                }
                "y" => {
                    pi_bound = matches!(
                        &value.kind,
                        ExprKind::ModuleAttr { module, name }
                            if module == "math" && name == "pi"
                    );
                }
                _ => {}
            }
        }
        assert!(sqrt_bound, "`sqrt` must bind to math.sqrt");
        assert!(pi_bound, "`pi` must bind to math.pi");
    }

    #[test]
    fn user_star_import_binds_public_exports_only() {
        let dir = TestDir::new("star-user");
        dir.write(
            "helper.py",
            "VALUE = 7\n\ndef add(a, b):\n    return a + b\n\n_private = 1\n",
        );
        let main = dir.write("main.py", "from helper import *\nprint(add(1, 2), VALUE)\n");
        let main_program = program(&main);
        let add = function_id(&main_program, "helper.add");
        use hydro_ir::{ExprKind, StmtKind};
        let entry = main_program.main_function();
        let mut add_called = false;
        let mut reads_value = false;
        for stmt in &entry.body {
            let StmtKind::Expr(expr) = &stmt.kind else {
                continue;
            };
            let ExprKind::Call {
                callee: hydro_ir::Callee::Builtin(hydro_ir::Builtin::Print),
                args,
            } = &expr.kind
            else {
                continue;
            };
            for arg in args {
                add_called |= calls_function(arg, add);
                reads_value |= matches!(
                    &arg.kind,
                    ExprKind::GlobalGet { module, name }
                        if module == "helper" && name == "VALUE"
                );
            }
        }
        assert!(add_called, "`add` must link to helper.add");
        assert!(reads_value, "`VALUE` must read helper.VALUE");

        // `_private` is not exported by a star import without `__all__`: the
        // bare read is an ordinary runtime module lookup, never a static
        // binding of the imported name.
        let bad = dir.write("bad.py", "from helper import *\nprint(_private)\n");
        let bad_program = program(&bad);
        let entry = bad_program.main_function();
        let mut reads_private = false;
        for stmt in &entry.body {
            let StmtKind::Expr(expr) = &stmt.kind else {
                continue;
            };
            let ExprKind::Call {
                callee: hydro_ir::Callee::Builtin(hydro_ir::Builtin::Print),
                args,
            } = &expr.kind
            else {
                continue;
            };
            for arg in args {
                reads_private |= matches!(
                    &arg.kind,
                    ExprKind::GlobalGet { name, .. } if name == "_private"
                );
            }
        }
        assert!(
            reads_private,
            "`_private` must be a runtime global read, not a star-import binding"
        );
    }

    #[test]
    fn user_star_import_honors_a_literal_all_in_order() {
        let dir = TestDir::new("star-all");
        dir.write(
            "helper.py",
            "__all__ = (\"keep\",)\n\ndef keep():\n    return 1\n\ndef drop():\n    return 2\n",
        );
        let good = dir.write("good.py", "from helper import *\nprint(keep())\n");
        let good_program = program(&good);
        assert_eq!(
            printed_call(&good_program),
            function_id(&good_program, "helper.keep")
        );

        // A name outside `__all__` is not statically bound by the star import;
        // the call is an ordinary runtime lookup of the module namespace.
        let bad = dir.write("bad.py", "from helper import *\nprint(drop())\n");
        let bad_program = program(&bad);
        let entry = bad_program.main_function();
        let mut callee = None;
        for stmt in &entry.body {
            let hydro_ir::StmtKind::Expr(expr) = &stmt.kind else {
                continue;
            };
            let hydro_ir::ExprKind::Call {
                callee: hydro_ir::Callee::Builtin(hydro_ir::Builtin::Print),
                args,
            } = &expr.kind
            else {
                continue;
            };
            if let Some(arg) = args.first() {
                if let hydro_ir::ExprKind::IndirectCall { callee: value, .. } = &arg.kind {
                    if let hydro_ir::ExprKind::GlobalGet { name, .. } = &value.kind {
                        callee = Some(name.clone());
                    }
                }
            }
        }
        assert_eq!(
            callee.as_deref(),
            Some("drop"),
            "`drop` must be a runtime lookup, not a `helper.drop` binding"
        );
    }

    #[test]
    fn pep562_getattr_module_resolves_missing_members_at_runtime() {
        // Pydantic 2.x exposes `BaseModel` through a `_dynamic_imports` map
        // behind module `__getattr__`; the static export table cannot see it.
        let dir = TestDir::new("pep562-dynamic");
        dir.write(
            "dynamic.py",
            r#"_dynamic_imports = {'BaseModel': 'dynamic_models'}

def __getattr__(name):
    if name not in _dynamic_imports:
        raise AttributeError(f"module 'dynamic' has no attribute {name!r}")

    from importlib import import_module
    return import_module(_dynamic_imports[name])
"#,
        );
        dir.write("dynamic_models.py", "class BaseModel:\n    pass\n");
        let main = dir.write(
            "main.py",
            "from dynamic import BaseModel\nvalue = BaseModel\n",
        );
        let program = program(&main);

        use hydro_ir::{ExprKind, StmtKind};
        let entry = program.main_function();
        let value = entry
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Assign { target, value } if entry.local(*target).name == "value" => {
                    Some(value)
                }
                _ => None,
            })
            .expect("entry assigns value");
        assert!(
            matches!(
                &value.kind,
                ExprKind::ModuleAttr { module, name }
                    if module == "dynamic" && name == "BaseModel"
            ),
            "the missing member must be read from the module value, got {:?}",
            value.kind
        );
    }

    #[test]
    fn pep562_getattr_nested_relative_import_loads_the_submodule() {
        // `__getattr__` implementations import their helper lazily
        // (`from . import _impl`). A declaration-only site-packages submodule
        // is preloaded, so the hook body can link the submodule by name.
        let _env = env_lock();
        let dir = TestDir::new("pep562-nested");
        let site = dir.path.join("site-packages");
        fs::create_dir_all(site.join("pkg")).expect("create package");
        fs::write(
            site.join("pkg").join("__init__.py"),
            "\
def __getattr__(name):
    from . import _impl
    return getattr(_impl, name)
",
        )
        .expect("write package init");
        fs::write(
            site.join("pkg").join("_impl.py"),
            "class BaseModel:\n    pass\n",
        )
        .expect("write submodule");
        let main = dir.write("main.py", "from pkg import BaseModel\nvalue = BaseModel\n");

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);
        assert!(
            program
                .functions
                .iter()
                .any(|function| function.name == "pkg._impl.<module>"),
            "the nested relative import must load `pkg._impl`"
        );

        use hydro_ir::{ExprKind, StmtKind};
        let entry = program.main_function();
        let value = entry
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Assign { target, value } if entry.local(*target).name == "value" => {
                    Some(value)
                }
                _ => None,
            })
            .expect("entry assigns value");
        assert!(
            matches!(
                &value.kind,
                ExprKind::ModuleAttr { module, name } if module == "pkg" && name == "BaseModel"
            ),
            "the missing member must be read from the package value, got {:?}",
            value.kind
        );
    }

    #[test]
    fn dynamic_import_dispatch_compiles_relative_submodules() {
        // pydantic 2.x exposes its public API through PEP 562 `__getattr__`
        // and a `_dynamic_imports` table of relative module names. No `import`
        // statement names `.main`, so the loader itself must compile it for the
        // runtime `importlib.import_module` call to find the module.
        let dir = TestDir::new("dynamic-dispatch");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            r#"from importlib import import_module

_dynamic_imports = {'Thing': (__spec__.parent, '.main')}

def __getattr__(name):
    if name not in _dynamic_imports:
        raise AttributeError(name)
    package, module_name = _dynamic_imports[name]
    module = import_module(module_name, package=package)
    return getattr(module, name)
"#,
        )
        .expect("write package init");
        fs::write(pkg.join("main.py"), "class Thing:\n    pass\n").expect("write submodule");
        let main = dir.write("main.py", "from pkg import Thing\nvalue = Thing\n");
        let program = program(&main);

        let initializers = initializer_names(&program);
        assert!(
            initializers.contains(&"pkg.main.<module>"),
            "the dispatched submodule must be compiled: {initializers:?}"
        );
        // The package body runs before the module it dispatches to, exactly
        // like `import_module` at attribute-access time in CPython.
        let package_at = initializers
            .iter()
            .position(|name| *name == "pkg.<module>")
            .expect("the package must initialize");
        let submodule_at = initializers
            .iter()
            .position(|name| *name == "pkg.main.<module>")
            .expect("the submodule must initialize");
        assert!(
            package_at < submodule_at,
            "the package must initialize first: {initializers:?}"
        );

        // `Thing` stays a runtime attribute read from the package value, so
        // the PEP 562 hook resolves it when the program reads it.
        use hydro_ir::{ExprKind, StmtKind};
        let entry = program.main_function();
        let value = entry
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Assign { target, value } if entry.local(*target).name == "value" => {
                    Some(value)
                }
                _ => None,
            })
            .expect("entry assigns value");
        assert!(
            matches!(
                &value.kind,
                ExprKind::ModuleAttr { module, name } if module == "pkg" && name == "Thing"
            ),
            "the missing member must be read from the package value, got {:?}",
            value.kind
        );
    }

    #[test]
    fn dynamic_import_dispatch_skips_unresolvable_and_external_names() {
        // Only relative literals that name a real module count as dispatch
        // entries: a missing module (`.not_a_module`), a literal whose table
        // entry names an external package base rather than this package
        // (`('pydantic_core', '.core_schema')`), an absolute import name
        // (`os`), a bare package reference (`.`) and unrelated strings are all
        // ignored.
        let dir = TestDir::new("dynamic-skip");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            r#""""Not a dispatch table: '.not_a_module'."""
from importlib import import_module

_suffixes = ['.py', '.not_a_module']
_UNRELATED = '.also_not_a_module'
_dynamic_imports = {
    'Missing': (__spec__.parent, '.not_a_module'),
    'External': ('pydantic_core', '.core_schema'),
    'Absolute': (__spec__.parent, 'os'),
    'Package': ('pydantic_core', '.'),
}

def _load(name):
    # A table inside a function body runs only when that function is called,
    # so it stays as lazy as a nested import.
    hidden = {'Hidden': (__spec__.parent, '.hidden')}
    return hidden[name]

def __getattr__(name):
    if name not in _dynamic_imports:
        raise AttributeError(name)
    package, module_name = _dynamic_imports[name]
    return getattr(import_module(module_name, package=package), name)
"#,
        )
        .expect("write package init");
        fs::write(pkg.join("hidden.py"), "class Hidden:\n    pass\n").expect("write hidden");
        let main = dir.write("main.py", "import pkg\nvalue = pkg\n");
        let program = program(&main);

        let initializers = initializer_names(&program);
        assert_eq!(
            initializers,
            vec!["pkg.<module>"],
            "only the package itself may initialize: {initializers:?}"
        );
        assert!(
            !program.functions.iter().any(|function| {
                function.name.contains("not_a_module")
                    || function.name.contains("also_not_a_module")
                    || function.name.contains("core_schema")
                    || function.name.starts_with("pkg.hidden")
                    || function.name.starts_with("os.")
            }),
            "unresolvable, external and function-local names must not pull modules"
        );
    }

    #[test]
    fn dynamic_import_dispatch_does_not_duplicate_a_static_submodule() {
        // `from . import helper` already links `pkg.helper`; the dispatch
        // table naming the same module must not compile a second unit.
        let dir = TestDir::new("dynamic-duplicate");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            r#"from importlib import import_module

from . import helper

_dynamic_imports = {'Thing': (__spec__.parent, '.helper')}

def __getattr__(name):
    if name not in _dynamic_imports:
        raise AttributeError(name)
    package, module_name = _dynamic_imports[name]
    return getattr(import_module(module_name, package=package), name)
"#,
        )
        .expect("write package init");
        fs::write(pkg.join("helper.py"), "Thing = 1\n").expect("write helper");
        let main = dir.write("main.py", "from pkg import Thing\nvalue = Thing\n");
        let program = program(&main);

        let helpers = program
            .functions
            .iter()
            .filter(|function| function.name == "pkg.helper.<module>")
            .count();
        assert_eq!(helpers, 1, "the submodule must stay one unit");
        let helper_initializers = initializer_names(&program)
            .iter()
            .filter(|name| **name == "pkg.helper.<module>")
            .count();
        assert_eq!(helper_initializers, 1, "one initializer per unit");
    }

    #[test]
    fn dynamic_import_dispatch_matches_the_pydantic_table_shape() {
        // The pinned pydantic 2.14 `__init__` names its public API through an
        // *annotated* `_dynamic_imports` table whose values are
        // `(__spec__.parent, '.module')` pairs, repeats one module under many
        // attribute names, keeps an `'__module__'` sentinel for the
        // `dataclasses` entry, and calls `import_module` from `__getattr__`.
        // `pkg.main` imports the package back (`from . import SUPPORT`), which
        // the real `pydantic.main` does too. Every relative target links once,
        // after the package body; the sentinel and the function-local f-string
        // name nothing.
        let dir = TestDir::new("dynamic-pydantic-shape");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            r#"from importlib import import_module

SUPPORT = 'support'

_dynamic_imports: 'dict[str, tuple[str, str]]' = {
    'dataclasses': (__spec__.parent, '__module__'),
    'Model': (__spec__.parent, '.main'),
    'create_model': (__spec__.parent, '.main'),
    'Field': (__spec__.parent, '.fields'),
}

def __getattr__(name):
    dynamic_attr = _dynamic_imports.get(name)
    if dynamic_attr is None:
        raise AttributeError(name)
    package, module_name = dynamic_attr
    if module_name == '__module__':
        return import_module(f'.{name}', package=package)
    module = import_module(module_name, package=package)
    return getattr(module, name)
"#,
        )
        .expect("write package init");
        fs::write(
            pkg.join("main.py"),
            "from . import SUPPORT\n\nclass Model:\n    support = SUPPORT\n",
        )
        .expect("write main");
        fs::write(
            pkg.join("fields.py"),
            "Field = 'field'\ncreate_model = None\n",
        )
        .expect("write fields");
        let main = dir.write(
            "main.py",
            "from pkg import Model, Field\nvalue = (Model, Field)\n",
        );
        let program = program(&main);

        let initializers = initializer_names(&program);
        for target in ["pkg.main.<module>", "pkg.fields.<module>"] {
            assert_eq!(
                initializers.iter().filter(|name| **name == target).count(),
                1,
                "each dispatched module must own exactly one unit: {initializers:?}"
            );
        }
        let package_at = initializers
            .iter()
            .position(|name| *name == "pkg.<module>")
            .expect("the package must initialize");
        for target in ["pkg.main.<module>", "pkg.fields.<module>"] {
            let at = initializers
                .iter()
                .position(|name| *name == target)
                .expect(target);
            assert!(
                package_at < at,
                "the package body must run before {target}: {initializers:?}"
            );
        }
        // The `__module__` sentinel (the `dataclasses` entry) names no module.
        assert!(
            !initializers
                .iter()
                .any(|name| name.starts_with("pkg.dataclasses")),
            "{initializers:?}"
        );
    }

    #[test]
    fn nested_package_dynamic_literals_stay_lazy() {
        // A top-level package's table is preloaded (`pkg` -> `.sub`), but a
        // nested package's table is not (`pkg.sub` -> `.leaf`). CPython only
        // reaches a nested package's `__getattr__`/`import_module` after the
        // enclosing package graph finished initializing, and eagerly compiling
        // such targets runs internal helpers before their parent publishes the
        // names they read (NumPy: `numpy._typing._dtype_like` reads
        // `numpy.dtype`, which `numpy._core` installs when its own body runs).
        let dir = TestDir::new("dynamic-nested");
        let pkg = dir.path.join("pkg");
        let sub = pkg.join("sub");
        fs::create_dir_all(&sub).expect("create subpackage");
        fs::write(
            pkg.join("__init__.py"),
            r#"from importlib import import_module

_dynamic_imports = {'Thing': (__spec__.parent, '.sub')}

def __getattr__(name):
    package, module_name = _dynamic_imports[name]
    return getattr(import_module(module_name, package=package), name)
"#,
        )
        .expect("write package init");
        fs::write(
            sub.join("__init__.py"),
            r#"from importlib import import_module

_dynamic_imports = {'Leaf': (__spec__.parent, '.leaf')}

def __getattr__(name):
    package, module_name = _dynamic_imports[name]
    return getattr(import_module(module_name, package=package), name)
"#,
        )
        .expect("write subpackage init");
        fs::write(sub.join("leaf.py"), "Leaf = 1\n").expect("write leaf");
        let main = dir.write("main.py", "from pkg import Thing\nvalue = Thing\n");
        let program = program(&main);

        let initializers = initializer_names(&program);
        assert!(
            initializers.contains(&"pkg.sub.<module>"),
            "the top-level package may dispatch to a nested package: {initializers:?}"
        );
        assert!(
            !initializers.contains(&"pkg.sub.leaf.<module>"),
            "a nested package's table stays lazy: {initializers:?}"
        );
    }

    #[test]
    fn optional_try_star_import_links_a_present_module() {
        // A module-level `try` body runs in normal execution order: when the
        // star-imported module compiles, its exports are linked eagerly, so a
        // `from helper import *` inside `try` is a real import rather than a
        // runtime error.
        let dir = TestDir::new("star-optional");
        dir.write("helper.py", "def add(a, b):\n    return a + b\n");
        let main = dir.write(
            "main.py",
            "try:\n    from helper import *\nexcept ImportError:\n    pass\n\nprint(add(1, 2))\n",
        );
        let program = program(&main);
        assert_eq!(printed_call(&program), function_id(&program, "helper.add"));
    }

    #[test]
    fn entry_module_binds_dunder_name_to_main() {
        let dir = TestDir::new("dunder-name");
        let main = dir.write("main.py", "print(__name__)\n");
        let program = program(&main);
        use hydro_ir::{Const, ExprKind, StmtKind};
        let entry = program.main_function();
        let mut found = false;
        for stmt in &entry.body {
            if let StmtKind::Assign { target, value } = &stmt.kind {
                if entry.local(*target).name == "__name__" {
                    found = matches!(&value.kind, ExprKind::Const(Const::Str(name)) if name.as_str() == "__main__");
                }
            }
        }
        assert!(found, "__name__ must be initialized to '__main__'");
    }

    #[test]
    fn unittest_entry_publishes_its_module_namespace() {
        // A `load_tests` hook (or `unittest.main()`) makes the entry unit a
        // unittest module: doctest reads `__test__` and the other bindings
        // through `sys.modules['__main__'].__dict__`, so they must be
        // mirrored even though no function of the unit reads them.
        let dir = TestDir::new("unittest-entry-namespace");
        let main = dir.write(
            "main.py",
            "__test__ = {'doctests': '>>> 1 + 1\\n2'}\n\
             def load_tests(loader, tests, pattern):\n    return tests\n",
        );
        let load_tests_program = program(&main);
        use hydro_ir::StmtKind;
        let published = |program: &Program| {
            program.main_function().body.iter().any(|stmt| {
                matches!(
                    &stmt.kind,
                    StmtKind::GlobalSet { module, name, .. }
                        if module == "__main__" && name == "__test__"
                )
            })
        };
        assert!(
            published(&load_tests_program),
            "a load_tests entry unit must publish its module namespace"
        );

        let plain = dir.write("plain.py", "value = 1\n");
        let plain_program = program(&plain);
        let publishes_unread = plain_program.main_function().body.iter().any(|stmt| {
            matches!(
                &stmt.kind,
                StmtKind::GlobalSet { module, name, .. }
                    if module == "__main__" && name == "value"
            )
        });
        assert!(
            !publishes_unread,
            "a normal entry unit keeps the narrow global mirroring"
        );
    }

    #[test]
    fn imported_module_docstring_is_importable() {
        // `from module import __doc__` is the NumPy re-export idiom
        // (`numpy/lib/array_utils.py`): the imported module publishes its
        // docstring as a module global.
        let dir = TestDir::new("dunder-doc");
        dir.write("helper.py", "\"\"\"Helper documentation.\"\"\"\n");
        let main = dir.write("main.py", "from helper import __doc__\nprint(__doc__)\n");
        let program = program(&main);

        use hydro_ir::{Const, ExprKind, StmtKind};
        assert_eq!(program.initializers.len(), 1);
        let helper = &program.functions[program.initializers[0] as usize];
        assert_eq!(helper.name, "helper.<module>");
        let mut published = None;
        for stmt in &helper.body {
            if let StmtKind::Assign { target, value } = &stmt.kind {
                if helper.local(*target).name == "__doc__" {
                    published = match &value.kind {
                        ExprKind::Const(Const::Str(text)) => Some(text.clone()),
                        _ => None,
                    };
                }
            }
        }
        assert_eq!(
            published.as_deref(),
            Some("Helper documentation."),
            "the docstring must be the module's __doc__"
        );

        // The importer reads helper's global table, not an entry-local copy.
        let entry = program.main_function();
        let mut imported = false;
        for stmt in &entry.body {
            if let StmtKind::Expr(expr) = &stmt.kind {
                if let ExprKind::Call { args, .. } = &expr.kind {
                    imported |= args.iter().any(|arg| {
                        matches!(
                            &arg.kind,
                            ExprKind::GlobalGet { module, name }
                                if module == "helper" && name == "__doc__"
                        )
                    });
                }
            }
        }
        assert!(imported, "print(__doc__) must read helper.__doc__");
    }

    #[test]
    fn undocumented_imported_module_docstring_is_none() {
        let dir = TestDir::new("dunder-doc-none");
        dir.write("helper.py", "VALUE = 1\n");
        let main = dir.write("main.py", "from helper import __doc__\nprint(__doc__)\n");
        let program = program(&main);

        use hydro_ir::{Const, ExprKind, StmtKind};
        let helper = &program.functions[program.initializers[0] as usize];
        assert!(
            helper.body.iter().any(|stmt| matches!(
                &stmt.kind,
                StmtKind::Assign { target, value }
                    if helper.local(*target).name == "__doc__"
                        && matches!(&value.kind, ExprKind::Const(Const::None))
            )),
            "an undocumented module binds __doc__ to None: {:?}",
            helper.body
        );

        let entry = program.main_function();
        assert!(
            entry.body.iter().any(|stmt| matches!(
                &stmt.kind,
                StmtKind::Expr(expr)
                    if matches!(
                        &expr.kind,
                        ExprKind::Call { args, .. }
                            if args.iter().any(|arg| matches!(
                                &arg.kind,
                                ExprKind::GlobalGet { module, name }
                                    if module == "helper" && name == "__doc__"
                            ))
                    )
            )),
            "print(__doc__) must read helper.__doc__"
        );
    }

    #[test]
    fn explicit_doc_assignment_replaces_the_docstring() {
        // CPython sets the module docstring first, then executes the body, so
        // a module-level `__doc__ = ...` replaces it.
        let dir = TestDir::new("dunder-doc-replace");
        dir.write(
            "helper.py",
            "\"\"\"Original documentation.\"\"\"\n\n__doc__ = \"Replaced documentation.\"\n",
        );
        let main = dir.write("main.py", "from helper import __doc__\nprint(__doc__)\n");
        let program = program(&main);

        use hydro_ir::{Const, ExprKind, StmtKind};
        let helper = &program.functions[program.initializers[0] as usize];
        let mut assigned = Vec::new();
        for stmt in &helper.body {
            if let StmtKind::Assign { target, value } = &stmt.kind {
                if helper.local(*target).name == "__doc__" {
                    if let ExprKind::Const(Const::Str(text)) = &value.kind {
                        assigned.push(text.to_string());
                    }
                }
            }
        }
        assert_eq!(
            assigned,
            vec![
                "Original documentation.".to_string(),
                "Replaced documentation.".to_string()
            ],
            "the docstring is bound first and the explicit assignment replaces it"
        );
    }

    // ------------------------------------------------------------------
    // Imports nested in functions and blocks
    // ------------------------------------------------------------------

    /// Returns the expression of the single `return` in `function`.
    fn returned_expression(program: &Program, function: FunctionId) -> &hydro_ir::Expr {
        use hydro_ir::StmtKind;
        program
            .function(function)
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::Return(Some(expr)) => Some(expr),
                _ => None,
            })
            .expect("function must return a value")
    }

    #[test]
    fn function_local_import_is_deferred_and_does_not_load_the_module() {
        let dir = TestDir::new("deferred-sibling");
        dir.write("helper.py", "def add(a, b):\n    return a + b\n");
        let main = dir.write(
            "main.py",
            "def run():\n    from helper import add\n    return add(1, 2)\n\nprint(run())\n",
        );
        let program = program(&main);

        let run = function_id(&program, "run");
        use hydro_ir::ExprKind;
        let ExprKind::IndirectCall { callee, .. } = &returned_expression(&program, run).kind else {
            panic!(
                "expected a deferred call, got {:?}",
                returned_expression(&program, run).kind
            );
        };
        assert!(
            matches!(
                &callee.kind,
                ExprKind::DeferredImport { module, member, .. }
                    if module == "helper" && member.as_deref() == Some("add")
            ),
            "the nested import must bind a deferred name: {:?}",
            callee.kind
        );
        assert!(
            program.initializers.is_empty(),
            "the nested import must not load helper eagerly"
        );
    }

    #[test]
    fn function_local_import_binds_a_deferred_package_submodule() {
        let dir = TestDir::new("deferred-submodule");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "").expect("write package init");
        fs::write(pkg.join("sub.py"), "def value():\n    return 7\n").expect("write submodule");
        let main = dir.write(
            "main.py",
            "def run():\n    from pkg import sub\n    return sub.value()\n\nprint(run())\n",
        );
        let program = program(&main);

        let run = function_id(&program, "run");
        use hydro_ir::ExprKind;
        let ExprKind::IndirectCall { callee, .. } = &returned_expression(&program, run).kind else {
            panic!(
                "expected a deferred call, got {:?}",
                returned_expression(&program, run).kind
            );
        };
        assert!(
            matches!(
                &callee.kind,
                ExprKind::DeferredImport { module, member, .. }
                    if module == "pkg.sub" && member.as_deref() == Some("value")
            ),
            "the nested submodule import must stay deferred and target the \
             submodule itself: {:?}",
            callee.kind
        );
        assert!(
            program.initializers.is_empty(),
            "the nested import must not load pkg"
        );
    }

    #[test]
    fn function_local_relative_import_links_the_sibling_module() {
        // A function-local relative import names a module of the importing
        // package, which the compiler has on hand: it is linked like a
        // module-level import, so the binding is static instead of a deferred
        // runtime stub (Hydro has no runtime Python compiler, so the stub of a
        // project module raises `ModuleNotFoundError` on every call).
        let dir = TestDir::new("linked-relative");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "").expect("write package init");
        fs::write(pkg.join("helper.py"), "def add(a, b):\n    return a + b\n")
            .expect("write helper");
        fs::write(
            pkg.join("sub.py"),
            "def run():\n    from .helper import add\n    return add(1, 2)\n",
        )
        .expect("write submodule");
        let main = dir.write("main.py", "from pkg.sub import run\nprint(run())\n");
        let program = program(&main);

        let helper_add = function_id(&program, "pkg.helper.add");
        let run = function_id(&program, "pkg.sub.run");
        use hydro_ir::ExprKind;
        let ExprKind::Call { callee, .. } = &returned_expression(&program, run).kind else {
            panic!(
                "expected a linked call, got {:?}",
                returned_expression(&program, run).kind
            );
        };
        assert_eq!(
            *callee,
            hydro_ir::Callee::Function(helper_add),
            "`from .helper import add` must link the sibling function"
        );
        let names = initializer_names(&program);
        assert!(
            names.contains(&"pkg.helper.<module>"),
            "the sibling module initializes: {names:?}"
        );
    }

    #[test]
    fn function_local_relative_import_in_a_package_hook_binds_the_submodule() {
        // `pkgx/__init__.py` provides an attribute from a function-local
        // relative import, both plainly and through a `global` declaration
        // (the `concurrent.futures.__getattr__` shape).
        let dir = TestDir::new("hook-relative");
        let pkg = dir.path.join("pkgx");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "def __getattr__(name):\n    global Sub\n    from .sub import Sub\n    return Sub\n",
        )
        .expect("write package init");
        fs::write(pkg.join("sub.py"), "class Sub:\n    pass\n").expect("write submodule");
        let main = dir.write("main.py", "import pkgx\nprint(pkgx.Sub)\n");
        let program = program(&main);

        use hydro_ir::{ExprKind, StmtKind};
        let hook = function_id(&program, "pkgx.__getattr__");
        let body = &program.function(hook).body;
        let mut store = None;
        for stmt in body {
            let block: &[hydro_ir::Stmt] = match &stmt.kind {
                StmtKind::If { then_body, .. } => then_body,
                _ => std::slice::from_ref(stmt),
            };
            store = store.or_else(|| {
                block.iter().find_map(|stmt| match &stmt.kind {
                    StmtKind::GlobalSet { name, value, .. } if name == "Sub" => Some(value),
                    _ => None,
                })
            });
        }
        let store = store.expect("the global declaration publishes the imported class");
        assert!(
            matches!(
                &store.kind,
                ExprKind::GlobalGet { module, name }
                    if module == "pkgx.sub" && name == "Sub"
            ),
            "the store reads the linked submodule global: {:?}",
            store.kind
        );
        assert!(
            program
                .functions
                .iter()
                .any(|function| function.name == "pkgx.sub.<module>"),
            "pkgx.sub must be compiled"
        );
    }

    #[test]
    fn function_local_import_of_a_missing_module_is_deferred() {
        let dir = TestDir::new("deferred-missing");
        let main = dir.write(
            "main.py",
            "def run():\n    from nowhere import thing\n    return thing()\n\nprint(run())\n",
        );
        // A nested import is not resolved at compile time, so a module that
        // does not exist only fails when the binding is read.
        let program = program(&main);
        let run = function_id(&program, "run");
        use hydro_ir::ExprKind;
        let ExprKind::IndirectCall { callee, .. } = &returned_expression(&program, run).kind else {
            panic!(
                "expected a deferred call, got {:?}",
                returned_expression(&program, run).kind
            );
        };
        assert!(matches!(
            &callee.kind,
            ExprKind::DeferredImport { module, member, .. }
                if module == "nowhere" && member.as_deref() == Some("thing")
        ));
    }

    #[test]
    fn nested_stdlib_import_in_a_cycle_initializes_after_its_importer() {
        // `weakref.py` imports `copy` from a function body while `copy`
        // imports `weakref` at module scope. Both are bundled stdlib sources:
        // the nested import is linked (a runtime stub could never import a
        // source module), and the initializer order keeps the importer first
        // because the target reads it back at module level. The acyclic shape
        // links eagerly too.
        let _env = env_lock();
        let dir = TestDir::new("nested-stdlib-cycle");
        let weakref_source = "def weak_method():\n\
             \x20   from copy import helper\n\
             \x20   return helper()\n";
        let main_source = "from weakref import weak_method\nresult = weak_method\n";

        {
            let stdlib = dir.path.join("cyclic-stdlib");
            fs::create_dir_all(&stdlib).expect("create stdlib root");
            fs::write(stdlib.join("weakref.py"), weakref_source).expect("write weakref");
            fs::write(
                stdlib.join("copy.py"),
                "import weakref\n\n\
                 _REF = weakref.ref\n\n\
                 def helper():\n    return 1\n",
            )
            .expect("write cyclic copy");
            let main = dir.write("cyclic_main.py", main_source);

            let _stdlib = EnvVar::set("HYDRO_STDLIB_DIR", stdlib.as_os_str());
            let _pythonpath = EnvVar::unset("PYTHONPATH");
            let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
            let program = program(&main);
            let names = initializer_names(&program);
            let weakref_at = names
                .iter()
                .position(|name| *name == "weakref.<module>")
                .unwrap_or_else(|| panic!("the importer initializes: {names:?}"));
            let copy_at = names
                .iter()
                .position(|name| *name == "copy.<module>")
                .unwrap_or_else(|| panic!("the cyclic target links: {names:?}"));
            assert!(
                weakref_at < copy_at,
                "the importer must initialize before the target it is read back from: {names:?}"
            );
            assert!(
                program
                    .functions
                    .iter()
                    .any(|function| function.name == "copy.helper"),
                "the linked target compiles its body"
            );
        }

        {
            let stdlib = dir.path.join("acyclic-stdlib");
            fs::create_dir_all(&stdlib).expect("create stdlib root");
            fs::write(stdlib.join("weakref.py"), weakref_source).expect("write weakref");
            fs::write(
                stdlib.join("copy.py"),
                "import math\n\n\
                 def helper():\n    return math.pi\n",
            )
            .expect("write acyclic copy");
            let main = dir.write("acyclic_main.py", main_source);

            let _stdlib = EnvVar::set("HYDRO_STDLIB_DIR", stdlib.as_os_str());
            let _pythonpath = EnvVar::unset("PYTHONPATH");
            let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
            let program = program(&main);
            let names = initializer_names(&program);
            assert!(
                names.contains(&"copy.<module>"),
                "an acyclic nested import links: {names:?}"
            );
            assert!(
                program
                    .functions
                    .iter()
                    .any(|function| function.name == "copy.helper"),
                "the linked target compiles its body"
            );
        }
    }

    #[test]
    fn nested_package_submodule_of_the_stdlib_links_across_a_lazy_cycle() {
        // `test.support.import_helper.ready_to_import` does
        // `from test.support import script_helper` from a function body, while
        // `script_helper` imports `test.support.import_helper` at module
        // scope. The submodule of a nested package is linked, and the importer
        // initializes first so `script_helper` reads an initialized
        // `import_helper` (its functions) instead of a half-built module.
        let _env = env_lock();
        let dir = TestDir::new("nested-package-submodule");
        let stdlib = dir.path.join("stdlib");
        fs::create_dir_all(stdlib.join("test/support")).expect("create stdlib tree");
        fs::write(stdlib.join("test/__init__.py"), "").expect("write test package");
        fs::write(stdlib.join("test/support/__init__.py"), "").expect("write support package");
        fs::write(
            stdlib.join("test/support/import_helper.py"),
            "def ready_to_import():\n\
             \x20   from test.support import script_helper\n\
             \x20   return script_helper.make_script\n",
        )
        .expect("write import_helper");
        fs::write(
            stdlib.join("test/support/script_helper.py"),
            "from test.support.import_helper import ready_to_import\n\n\
             def make_script():\n    return 1\n",
        )
        .expect("write script_helper");
        let main = dir.write(
            "main.py",
            "from test.support import import_helper\nresult = import_helper.ready_to_import\n",
        );

        let _stdlib = EnvVar::set("HYDRO_STDLIB_DIR", stdlib.as_os_str());
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let program = program(&main);
        let names = initializer_names(&program);
        let helper_at = names
            .iter()
            .position(|name| *name == "test.support.import_helper.<module>")
            .unwrap_or_else(|| panic!("the importer initializes: {names:?}"));
        let script_at = names
            .iter()
            .position(|name| *name == "test.support.script_helper.<module>")
            .unwrap_or_else(|| panic!("the nested package submodule links: {names:?}"));
        assert!(
            helper_at < script_at,
            "the importer must initialize before script_helper: {names:?}"
        );
        assert!(
            program
                .functions
                .iter()
                .any(|function| function.name == "test.support.script_helper.make_script"),
            "the linked submodule compiles its body"
        );
        // The function-local import binds the module value statically, so the
        // function returns `script_helper.make_script` rather than a deferred
        // runtime stub that cannot import a source module.
        use hydro_ir::ExprKind;
        let ready = function_id(&program, "test.support.import_helper.ready_to_import");
        let returned = returned_expression(&program, ready);
        assert!(
            !matches!(&returned.kind, ExprKind::DeferredImport { .. }),
            "the nested submodule import must be linked: {:?}",
            returned.kind
        );
    }

    #[test]
    fn nested_cycle_orders_a_decorated_value_before_its_importer() {
        // Three-module cycle with the `test.support` shape: the package links
        // `import_helper` from a function body, `import_helper` reads from
        // `os_helper` at module level, and `os_helper` imports the still
        // initializing package back. `temp_dir` is decorated, so it binds the
        // decorator's result and is exported through the module global table,
        // not as a compiled function handle. Treating the module-level
        // `from .os_helper import unlink, temp_dir` as handle-only (soft) let
        // the cycle breaker drop it instead of the function-local
        // `pkg -> import_helper` edge; `import_helper` then initialized before
        // `os_helper` and the from-import read a half-built module
        // (`NameError: name 'temp_dir' is not defined`). The value import is a
        // hard edge, while the function-local import stays the soft boundary.
        let dir = TestDir::new("nested-value-cycle");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "def helper():\n    from .import_helper import value\n    return value()\n",
        )
        .expect("write package init");
        fs::write(
            pkg.join("import_helper.py"),
            "from .os_helper import unlink, temp_dir\n\n\
             def value():\n    return unlink('x')\n",
        )
        .expect("write import_helper");
        fs::write(
            pkg.join("os_helper.py"),
            "import pkg\n\n\
             def passthrough(fn):\n    return fn\n\n\
             def unlink(path):\n    return path\n\n\
             @passthrough\n\
             def temp_dir():\n    return 1\n",
        )
        .expect("write os_helper");
        let main = dir.write("main.py", "import pkg\nprint(pkg.helper())\n");
        let program = program(&main);

        let names = initializer_names(&program);
        let position = |name: &str| {
            names
                .iter()
                .position(|current| *current == name)
                .unwrap_or_else(|| panic!("missing initializer '{name}': {names:?}"))
        };
        let package = position("pkg.<module>");
        let os_helper = position("pkg.os_helper.<module>");
        let import_helper = position("pkg.import_helper.<module>");
        assert!(
            package < os_helper,
            "the package initializes before the helper reading it back: {names:?}"
        );
        assert!(
            os_helper < import_helper,
            "the module-level from-import of the decorated `temp_dir` must wait for \
             os_helper: {names:?}"
        );
        assert!(
            program
                .functions
                .iter()
                .any(|function| function.name == "pkg.os_helper.temp_dir"),
            "the cyclic target compiles its decorated definition"
        );
    }

    #[test]
    fn module_level_try_import_links_a_sibling_source_module() {
        let dir = TestDir::new("try-source");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "try:\n    from . import sub\nexcept ImportError:\n    pass\n\ndef get():\n    return sub.value()\n",
        )
        .expect("write package init");
        fs::write(pkg.join("sub.py"), "def value():\n    return 7\n").expect("write submodule");
        let main = dir.write("main.py", "from pkg import get\nprint(get())\n");
        let program = program(&main);

        // The try body runs in normal order, so `sub` is compiled and
        // initialized before the package body, exactly like an eager import.
        let sub_value = function_id(&program, "pkg.sub.value");
        let get = function_id(&program, "pkg.get");
        use hydro_ir::{Callee, ExprKind, StmtKind};
        let returned = returned_expression(&program, get);
        assert!(
            matches!(
                &returned.kind,
                ExprKind::Call {
                    callee: Callee::Function(id),
                    ..
                } if *id == sub_value
            ),
            "pkg.get must call the linked submodule function: {:?}",
            returned.kind
        );

        assert_eq!(program.initializers.len(), 2, "{:?}", program.initializers);
        let names: Vec<&str> = program
            .initializers
            .iter()
            .map(|id| program.functions[*id as usize].name.as_str())
            .collect();
        assert_eq!(names, vec!["pkg.sub.<module>", "pkg.<module>"]);

        // The try body binds the preloaded submodule through a real module
        // reference; it does not execute the import twice.
        let pkg_init = &program.functions[program.initializers[1] as usize].body;
        let stored = pkg_init
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::GlobalSet { name, value, .. } if name == "sub" => Some(value),
                StmtKind::Try { body, .. } => body.iter().find_map(|inner| match &inner.kind {
                    StmtKind::GlobalSet { name, value, .. } if name == "sub" => Some(value),
                    _ => None,
                }),
                _ => None,
            })
            .expect("the try body must bind `sub`");
        assert!(
            matches!(&stored.kind, ExprKind::ModuleRef { module } if module == "pkg.sub"),
            "the binding must be a module reference: {:?}",
            stored.kind
        );
    }

    #[test]
    fn module_try_import_initializes_the_local_a_handler_shadows() {
        // `uuid.py` imports the native `_uuid` extension in a module-level
        // `try` whose `except ImportError:` handler rebinds `_uuid = None`.
        // That handler assignment claims a module-local slot, which shadows
        // the compile-time import binding for the reads that follow, so the
        // import statement must initialize the slot itself. Before this, an
        // infallible (native) import emitted no binding and the try body read
        // an uninitialized local — `_uuid` was `None` at the
        // `_uuid.has_stable_extractable_node` read.
        let dir = TestDir::new("try-import-shadowed-local");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "try:\n    import _uuid\n    STABLE = _uuid.has_stable_extractable_node\nexcept ImportError:\n    _uuid = None\n    STABLE = False\n",
        )
        .expect("write package init");
        let main = dir.write("main.py", "import pkg\nprint(pkg.STABLE)\n");
        let program = program(&main);

        use hydro_ir::StmtKind;
        let init = &program.functions[program.initializers[0] as usize];
        assert_eq!(init.name, "pkg.<module>");
        let mut local_binding = false;
        let mut global_binding = false;
        // A multi-binding import statement is wrapped in `if True:` so every
        // store runs where the statement runs.
        fn scan_local_import(
            body: &[hydro_ir::Stmt],
            init: &hydro_ir::Function,
            local_binding: &mut bool,
            global_binding: &mut bool,
        ) {
            use hydro_ir::{ExprKind, StmtKind};
            for stmt in body {
                match &stmt.kind {
                    StmtKind::Assign { target, value } if init.local(*target).name == "_uuid" => {
                        *local_binding = matches!(
                            &value.kind,
                            ExprKind::ModuleRef { module } if module == "_uuid"
                        );
                    }
                    StmtKind::GlobalSet { name, value, .. } if name == "_uuid" => {
                        *global_binding = matches!(&value.kind, ExprKind::Local(_));
                    }
                    StmtKind::If { then_body, .. } => {
                        scan_local_import(then_body, init, local_binding, global_binding);
                    }
                    _ => {}
                }
            }
        }
        for stmt in &init.body {
            let StmtKind::Try { body, .. } = &stmt.kind else {
                continue;
            };
            scan_local_import(body, init, &mut local_binding, &mut global_binding);
        }
        assert!(
            local_binding,
            "the import must initialize the `_uuid` local the handler shadows"
        );
        assert!(
            global_binding,
            "the module value must be published from the same local"
        );
    }

    #[test]
    fn a_prior_units_builtin_binding_does_not_shadow_it_in_the_next_unit() {
        // `pkg/__init__.py` binds `type`; `pkg/child.py` still calls the
        // builtin. Each unit is lowered against its own module bindings, so the
        // child's `type` must stay a builtin call and never become a runtime
        // global read of the package's table (where `type` is a string; a
        // leaked lookup is what made pydantic's preloaded `copy` see a foreign
        // global).
        let dir = TestDir::new("builtin-unit-isolation");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "type = 'shadowed in the package'\n",
        )
        .expect("write package init");
        fs::write(pkg.join("child.py"), "value = type(1)\n").expect("write child");
        let main = dir.write("main.py", "from pkg.child import value\nprint(value)\n");
        let program = program(&main);

        use hydro_ir::{Callee, ExprKind, StmtKind};
        let child = program.function(function_id(&program, "pkg.child.<module>"));
        let mut builtin_call = false;
        let mut leaked_global = false;
        for stmt in &child.body {
            let StmtKind::Assign { target: _, value } = &stmt.kind else {
                continue;
            };
            match &value.kind {
                ExprKind::Call { callee, .. } => {
                    builtin_call = matches!(callee, Callee::Builtin(hydro_ir::Builtin::Type));
                }
                ExprKind::GlobalGet { name, .. } if name == "type" => leaked_global = true,
                _ => {}
            }
        }
        assert!(
            !leaked_global,
            "the child's `type` must not read another unit's global"
        );
        assert!(
            builtin_call,
            "the child must call the builtin `type`: {:?}",
            child.body
        );
    }

    #[test]
    fn module_level_try_import_of_a_missing_submodule_is_a_runtime_import() {
        let dir = TestDir::new("try-missing");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "try:\n    from . import missing\nexcept ImportError:\n    pass\n\ndef get():\n    return missing\n",
        )
        .expect("write package init");
        let main = dir.write("main.py", "from pkg import get\nprint(get())\n");
        let program = program(&main);
        use hydro_ir::ExprKind;

        // Nothing was preloaded: the handler owns the missing import, so the
        // statement performs it at runtime, where the failed from-import
        // (`cannot import name 'missing' from 'pkg'`) runs the `except
        // ImportError` handler, and reads go through the module global table so
        // the handler's fallback is visible.
        assert_eq!(program.initializers.len(), 1, "{:?}", program.initializers);
        assert_eq!(
            program.functions[program.initializers[0] as usize].name,
            "pkg.<module>"
        );
        let init = &program.functions[program.initializers[0] as usize].body;
        let stored = stored_global(init, "missing").expect("the try body must perform the import");
        assert!(
            matches!(
                &stored.kind,
                ExprKind::DeferredImport { module, member, .. }
                    if module == "pkg" && member.as_deref() == Some("missing")
            ),
            "the missing submodule must be imported at runtime: {:?}",
            stored.kind
        );

        let get = function_id(&program, "pkg.get");
        let returned = returned_expression(&program, get);
        assert!(
            matches!(
                &returned.kind,
                ExprKind::GlobalGet { module, name }
                    if module == "pkg" && name == "missing"
            ),
            "the binding must be read from the module globals: {:?}",
            returned.kind
        );
    }

    #[test]
    fn module_level_try_import_of_an_extension_submodule_uses_the_loader() {
        let dir = TestDir::new("try-extension");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "try:\n    from . import ext\nexcept ImportError:\n    pass\n\ndef get():\n    return ext.value()\n",
        )
        .expect("write package init");
        let so = dir.add_extension("pkg/ext.abi3.so");
        let expected = fs::canonicalize(&so)
            .expect("canonical extension path")
            .to_string_lossy()
            .into_owned();
        let main = dir.write("main.py", "from pkg import get\nprint(get())\n");
        let program = program(&main);
        use hydro_ir::ExprKind;

        // The extension is not a compiled unit: the `try` body imports it at
        // runtime, keeping the shared object, so a load failure runs the
        // handler and reads go through the module global table.
        assert_eq!(program.initializers.len(), 1, "{:?}", program.initializers);
        let init = &program.functions[program.initializers[0] as usize].body;
        let stored = stored_global(init, "ext").expect("the try body must perform the import");
        assert!(
            matches!(
                &stored.kind,
                ExprKind::DeferredImport { module, member, path }
                    if module == "pkg.ext"
                        && member.is_none()
                        && path.as_deref() == Some(expected.as_str())
            ),
            "the extension must be imported at runtime: {:?}",
            stored.kind
        );

        let get = function_id(&program, "pkg.get");
        let returned = returned_expression(&program, get);
        let ExprKind::IndirectCall { callee, args, .. } = &returned.kind else {
            panic!("expected an extension method call, got {:?}", returned.kind);
        };
        let ExprKind::GetAttr { object, name } = &callee.kind else {
            panic!("expected an attribute read, got {:?}", callee.kind);
        };
        assert_eq!(name, "value");
        assert!(args.is_empty(), "{args:?}");
        assert!(
            matches!(
                &object.kind,
                ExprKind::GlobalGet { module, name }
                    if module == "pkg" && name == "ext"
            ),
            "the member must be read from the module global: {:?}",
            object.kind
        );
    }

    /// The expression behind a value published into the global table.
    ///
    /// An optional import stores the deferred import in a module local
    /// (`Assign { value: DeferredImport }`) and then publishes that local, so a
    /// `Local` store resolves to the expression assigned to it in the same
    /// block. Every other store publishes its value directly.
    fn published_value<'a>(
        stmts: &'a [hydro_ir::Stmt],
        value: &'a hydro_ir::Expr,
    ) -> &'a hydro_ir::Expr {
        let hydro_ir::ExprKind::Local(local) = &value.kind else {
            return value;
        };
        stmts
            .iter()
            .find_map(|stmt| match &stmt.kind {
                hydro_ir::StmtKind::Assign { target, value } if target == local => Some(value),
                _ => None,
            })
            .unwrap_or(value)
    }

    /// Value stored into module global `name` by the entries of `stmts`.
    ///
    /// A store of a module local resolves through the assignment that produced
    /// the local, so an optional import is observed as the import it performs.
    fn stored_global<'a>(stmts: &'a [hydro_ir::Stmt], name: &str) -> Option<&'a hydro_ir::Expr> {
        use hydro_ir::StmtKind;
        stmts.iter().find_map(|stmt| match &stmt.kind {
            StmtKind::GlobalSet {
                name: bound, value, ..
            } if bound == name => Some(published_value(stmts, value)),
            StmtKind::Try { body, handlers, .. } => stored_global(body, name).or_else(|| {
                handlers
                    .iter()
                    .find_map(|handler| stored_global(&handler.body, name))
            }),
            StmtKind::If {
                then_body,
                else_body,
                ..
            } => stored_global(then_body, name).or_else(|| stored_global(else_body, name)),
            _ => None,
        })
    }

    #[test]
    fn optional_import_of_a_missing_native_member_runs_its_handler() {
        // `from _socket import NOPE` names no native member. Inside a `try`
        // whose handler catches `ImportError` the statement is deferred
        // through the extension shared object, so the handler binds the
        // fallback instead of the compiler rejecting the program. The fixture
        // makes the resolved shared object independent of the host's Python
        // installation.
        let dir = TestDir::new("optional-native-member");
        let so = dir.add_extension("_socket.so");
        let expected = fs::canonicalize(&so)
            .expect("canonical extension path")
            .to_string_lossy()
            .into_owned();
        let main = dir.write(
            "main.py",
            "try:\n    from _socket import NOPE\nexcept ImportError:\n    NOPE = 42\n\nprint(NOPE)\n",
        );
        let program = program(&main);
        use hydro_ir::ExprKind;

        let entry = program.main_function();
        let imported = stored_global(&entry.body, "NOPE").expect("the try body must import NOPE");
        assert!(
            matches!(
                &imported.kind,
                ExprKind::DeferredImport { module, member, path }
                    if module == "_socket"
                        && member.as_deref() == Some("NOPE")
                        && path.as_deref() == Some(expected.as_str())
            ),
            "expected a deferred extension import, got {:?}",
            imported.kind
        );

        // The handler publishes its fallback in the module global table.
        let handlers = entry
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                hydro_ir::StmtKind::Try { handlers, .. } => Some(handlers),
                _ => None,
            })
            .expect("the entry module must contain the `try`");
        let fallback = handlers[0]
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                hydro_ir::StmtKind::GlobalSet {
                    name, value: bound, ..
                } if name == "NOPE" => Some(published_value(&handlers[0].body, bound)),
                _ => None,
            })
            .expect("the handler must bind the fallback");
        assert!(
            matches!(&fallback.kind, ExprKind::Const(hydro_ir::Const::Int(42))),
            "expected the fallback value, got {:?}",
            fallback.kind
        );
    }

    #[test]
    fn optional_import_of_a_missing_user_member_is_a_runtime_import() {
        // The sibling module compiles, but it does not provide the imported
        // name: only the handler can supply it, so the import runs at runtime.
        let dir = TestDir::new("optional-user-member");
        dir.write("helper.py", "def add(a, b):\n    return a + b\n");
        let main = dir.write(
            "main.py",
            "try:\n    from helper import nope\nexcept ImportError:\n    nope = 0\n\nprint(nope)\n",
        );
        let program = program(&main);
        use hydro_ir::ExprKind;

        let entry = program.main_function();
        let imported = stored_global(&entry.body, "nope").expect("the try body must import nope");
        assert!(
            matches!(
                &imported.kind,
                ExprKind::DeferredImport { module, member, path }
                    if module == "helper"
                        && member.as_deref() == Some("nope")
                        && path.is_none()
            ),
            "expected a runtime import, got {:?}",
            imported.kind
        );
    }

    #[test]
    fn optional_import_of_a_linked_member_keeps_the_static_binding() {
        // The named function exists in a linked module, so the import cannot
        // fail and stays a compile-time link.
        let dir = TestDir::new("optional-linked-member");
        dir.write("helper.py", "def add(a, b):\n    return a + b\n");
        let main = dir.write(
            "main.py",
            "try:\n    from helper import add\nexcept ImportError:\n    add = None\n\nprint(add(1, 2))\n",
        );
        let program = program(&main);
        assert_eq!(printed_call(&program), function_id(&program, "helper.add"));
        let entry = program.main_function();
        assert!(
            stored_global(&entry.body, "add").is_none(),
            "a guaranteed import must not run at runtime: {:?}",
            entry.body
        );
    }

    #[test]
    fn submodule_can_import_an_initializing_package_member() {
        let dir = TestDir::new("initializing-parent");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "from .child import run\n\ndef greeting():\n    return 1\n",
        )
        .expect("write package init");
        fs::write(
            pkg.join("child.py"),
            "from . import greeting\n\ndef run():\n    return greeting()\n",
        )
        .expect("write child");
        let main = dir.write("main.py", "from pkg.child import run\nprint(run())\n");
        let program = program(&main);

        let run = function_id(&program, "pkg.child.run");
        use hydro_ir::{ExprKind, StmtKind};
        let callee = match &returned_expression(&program, run).kind {
            ExprKind::IndirectCall { callee, .. } | ExprKind::CallKw { callee, .. } => callee,
            other => panic!("expected a call to the package member, got {other:?}"),
        };
        assert!(
            matches!(
                &callee.kind,
                ExprKind::GlobalGet { module, name } if module == "pkg" && name == "greeting"
            ),
            "the initializing package member must be read late: {:?}",
            callee.kind
        );

        // The package initializer mirrors `greeting` for that late read.
        let mirrored = program.initializers.iter().any(|id| {
            program.functions[*id as usize].body.iter().any(
                |stmt| matches!(&stmt.kind, StmtKind::GlobalSet { name, .. } if name == "greeting"),
            )
        });
        assert!(mirrored, "pkg's function must be mirrored as a global");
    }

    #[test]
    fn initializing_package_function_is_not_read_before_the_package_body() {
        // Package cycle: `pkg` imports `pkg.child` before defining
        // `greeting`, and `pkg.child` imports `greeting` back from `pkg`.
        // The child initializer runs first, so it must not eagerly read
        // `pkg.greeting`; the compile-time binding resolves the name when
        // `run()` executes, after the package body mirrored the function.
        let dir = TestDir::new("initializing-parent-order");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "from .child import run\n\ndef greeting():\n    return 'hi'\n",
        )
        .expect("write package init");
        fs::write(
            pkg.join("child.py"),
            "from . import greeting\n\ndef run():\n    return greeting()\n",
        )
        .expect("write child");
        let main = dir.write("main.py", "from pkg.child import run\nprint(run())\n");
        let program = program(&main);

        use hydro_ir::{ExprKind, StmtKind};
        let initializer = |name: &str| {
            program
                .initializers
                .iter()
                .copied()
                .find(|id| program.functions[*id as usize].name == name)
                .unwrap_or_else(|| panic!("missing initializer {name}"))
        };
        let child = initializer("pkg.child.<module>");
        let package = initializer("pkg.<module>");
        assert!(
            child < package,
            "the package dependency initializes before the package body"
        );

        let eager_read =
            program.functions[child as usize]
                .body
                .iter()
                .any(|stmt| match &stmt.kind {
                    StmtKind::GlobalSet { value, .. } => matches!(
                        &value.kind,
                        ExprKind::GlobalGet { module, name }
                            if module == "pkg" && name == "greeting"
                    ),
                    _ => false,
                });
        assert!(
            !eager_read,
            "the child initializer must not read pkg.greeting before the package body runs"
        );

        let mirrored =
            program.functions[package as usize]
                .body
                .iter()
                .any(|stmt| match &stmt.kind {
                    StmtKind::GlobalSet { name, value, .. } if name == "greeting" => {
                        matches!(&value.kind, ExprKind::FunctionRef(_))
                    }
                    _ => false,
                });
        assert!(
            mirrored,
            "the package body must mirror the function value for the late read"
        );
    }

    #[test]
    fn relative_from_import_binds_an_initializing_sibling_submodule() {
        // `pkg.numeric` imports `pkg.shape`, which imports `pkg.numeric` back.
        // CPython resolves `from . import numeric` through the import system,
        // so the binding is the (partially initialized) module object, never a
        // `pkg` attribute. NumPy's `numpy._core/shape_base.py` imports
        // `numeric` exactly like this, while `numeric` imports `shape_base`.
        let dir = TestDir::new("initializing-sibling");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "from . import numeric\n").expect("write package init");
        fs::write(
            pkg.join("numeric.py"),
            "from . import shape\n\ndef value():\n    return 1\n",
        )
        .expect("write numeric");
        fs::write(
            pkg.join("shape.py"),
            "from . import numeric\n\ndef get():\n    return numeric.value()\n",
        )
        .expect("write shape");
        let main = dir.write("main.py", "from pkg.shape import get\nprint(get())\n");
        let program = program(&main);

        // `shape` initializes first (it is `numeric`'s dependency) and binds
        // the still-initializing sibling by identity, not through `pkg`.
        let shape = function_id(&program, "pkg.shape.<module>");
        use hydro_ir::{ExprKind, StmtKind};
        let stored = program.functions[shape as usize]
            .body
            .iter()
            .find_map(|stmt| match &stmt.kind {
                StmtKind::GlobalSet { name, value, .. } if name == "numeric" => Some(value),
                _ => None,
            })
            .expect("shape must bind `numeric`");
        assert!(
            matches!(&stored.kind, ExprKind::ModuleRef { module } if module == "pkg.numeric"),
            "the binding must be the module itself: {:?}",
            stored.kind
        );
    }

    #[test]
    fn type_checking_guarded_imports_are_not_resolved() {
        let dir = TestDir::new("type-checking");
        let main = dir.write(
            "main.py",
            "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    import nowhere\n\nprint(1)\n",
        );
        // A missing module inside the guard must not be reported.
        let program = program(&main);
        use hydro_ir::StmtKind;
        assert!(
            program
                .main_function()
                .body
                .iter()
                .all(|stmt| !matches!(stmt.kind, StmtKind::If { .. })),
            "the type-checking branch must not be lowered"
        );
    }

    #[test]
    fn nested_mutual_imports_are_not_cycles() {
        let dir = TestDir::new("deferred-cycle");
        dir.write(
            "a.py",
            "def f():\n    from b import g\n    return g()\n\ndef h():\n    return 1\n",
        );
        dir.write(
            "b.py",
            "def g():\n    from a import f\n    return f()\n\ndef only():\n    return 2\n",
        );
        let main = dir.write("main.py", "from a import f\nprint(f())\n");
        let program = program(&main);

        // a's import of b is inside a function, so b is neither loaded nor
        // linked: there is no cycle, and `f` binds `g` as a deferred name.
        assert!(
            !program
                .functions
                .iter()
                .any(|function| function.name == "b.g"),
            "b must not be compiled"
        );
        let f = function_id(&program, "a.f");
        use hydro_ir::ExprKind;
        let ExprKind::IndirectCall { callee, .. } = &returned_expression(&program, f).kind else {
            panic!(
                "a.f must call a deferred name, got {:?}",
                returned_expression(&program, f).kind
            );
        };
        assert!(
            matches!(
                &callee.kind,
                ExprKind::DeferredImport { module, member, .. }
                    if module == "b" && member.as_deref() == Some("g")
            ),
            "a.f must bind b.g as a deferred call: {:?}",
            callee.kind
        );
        assert_eq!(
            program.initializers.len(),
            1,
            "only a's module body is an initializer"
        );
    }

    #[test]
    fn entry_module_does_not_mirror_unread_loop_locals_but_imported_modules_do() {
        let dir = TestDir::new("entry-mirror");
        dir.write(
            "helper.py",
            "total = 0\nfor i in range(3):\n    total = total + i\n",
        );
        let main = dir.write(
            "main.py",
            "from helper import total\n\nn = 0\nacc = 0\nwhile n < 3:\n    acc = acc + n\n    n = n + 1\nprint(total + acc)\n",
        );
        let program = program(&main);

        // The entry module has no importers, so its top-level loop locals stay
        // local: storing them on every iteration is pure overhead.
        let entry_names = global_set_names(&program.main_function().body);
        assert!(
            !entry_names.iter().any(|name| name == "n" || name == "acc"),
            "entry loop locals must not be mirrored: {entry_names:?}"
        );

        // Imported units stay fully mirrored because an importer may read any
        // exported name.
        assert_eq!(program.initializers.len(), 1);
        let helper_names =
            global_set_names(&program.functions[program.initializers[0] as usize].body);
        assert!(
            helper_names.iter().any(|name| name == "total"),
            "the imported module must still mirror its globals: {helper_names:?}"
        );
    }

    #[test]
    fn imported_modules_skip_their_main_blocks() {
        let dir = TestDir::new("main-guard");
        dir.write(
            "helper.py",
            "def add(a, b):\n    return a + b\n\nif __name__ == \"__main__\":\n    import nowhere\n    print(add(1, 2))\n",
        );
        let main = dir.write(
            "main.py",
            "from helper import add\n\nif __name__ == \"__main__\":\n    print(add(1, 2))\n",
        );
        let program = program(&main);

        // The entry's own main block is live and keeps its body.
        use hydro_ir::StmtKind;
        assert!(
            program.main_function().body.iter().any(
                |stmt| matches!(&stmt.kind, StmtKind::If { then_body, .. } if !then_body.is_empty())
            ),
            "the entry's __main__ block must still be lowered"
        );
    }

    /// Initializer slot of the module body `name` (`<dotted module>.<module>`).
    fn initializer_slot(program: &Program, name: &str) -> Option<usize> {
        program
            .initializers
            .iter()
            .position(|id| program.functions[*id as usize].name == name)
    }

    #[test]
    fn nested_site_package_import_links_when_the_site_directory_has_any_name() {
        // The pinned ecosystem tree is called `site`, not `site-packages`.
        // A submodule referenced only from a nested block must still be
        // preloaded from that tree; before the fix the literal directory-name
        // check skipped it and the runtime reported `No module named`.
        let _env = env_lock();
        let dir = TestDir::new("site-any-name");
        let site = dir.path.join("site");
        let project = dir.path.join("project");
        fs::create_dir_all(site.join("pkg")).expect("create site package");
        fs::create_dir_all(&project).expect("create project");
        fs::write(
            site.join("pkg").join("__init__.py"),
            "def __getattr__(name):\n    import pkg.sub as sub\n    return sub\n",
        )
        .expect("write package init");
        fs::write(site.join("pkg").join("sub.py"), "VALUE = 7\n").expect("write submodule");
        let main = project.join("main.py");
        fs::write(&main, "import pkg\nprint(pkg.sub.VALUE)\n").expect("write entry");

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);
        assert!(
            initializer_slot(&program, "pkg.sub.<module>").is_some(),
            "the nested submodule must be linked from a site tree with any name: {:?}",
            program
                .initializers
                .iter()
                .map(|id| &program.functions[*id as usize].name)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn nested_import_of_a_bundled_stdlib_module_is_preloaded() {
        // The official `test_math.py` does `from doctest import DocFileSuite`
        // inside `load_tests`. `doctest` is vendored pure stdlib and Hydro has
        // no runtime compiler, so a deferred stub raises
        // `ModuleNotFoundError: No module named 'doctest'` even though it
        // ships with Hydro. The deferred preload must link it exactly like a
        // nested site-package import.
        let _env = env_lock();
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let _venv = EnvVar::unset("VIRTUAL_ENV");
        let _conda = EnvVar::unset("CONDA_PREFIX");
        let _stdlib_dir = EnvVar::unset("HYDRO_STDLIB_DIR");
        let dir = TestDir::new("nested-stdlib");
        let main = dir.write(
            "main.py",
            "import linecache\n\
             \n\
             def load_tests():\n\
             \x20   from doctest import DocFileSuite\n\
             \x20   return DocFileSuite\n\
             \n\
             def getline():\n\
             \x20   from linecache import getline as read_line\n\
             \x20   return read_line\n\
             \n\
             print(linecache.getline)\n",
        );
        let program = program(&main);
        assert!(
            initializer_slot(&program, "doctest.<module>").is_some(),
            "the bundled stdlib module must be preloaded: {:?}",
            initializer_names(&program)
        );

        // The nested `from` binds the linked function: a runtime stub would
        // look the module up at call time and raise `ModuleNotFoundError`.
        use hydro_ir::ExprKind;
        let load_tests = function_id(&program, "load_tests");
        let target = function_id(&program, "doctest.DocFileSuite");
        let returned = returned_expression(&program, load_tests);
        assert!(
            matches!(&returned.kind, ExprKind::FunctionRef(id) if *id == target),
            "the nested import must bind the linked function: {:?}",
            returned.kind
        );

        // `linecache` is linked by the module-level import, so the nested
        // record must be replaced by a dependency edge instead of staying a
        // runtime stub.
        let nested = function_id(&program, "getline");
        let already_linked = function_id(&program, "linecache.getline");
        let returned = returned_expression(&program, nested);
        assert!(
            matches!(&returned.kind, ExprKind::FunctionRef(id) if *id == already_linked),
            "an already-linked bundled module must bind statically: {:?}",
            returned.kind
        );
    }

    #[test]
    fn session_nested_import_of_a_bundled_stdlib_module_is_preloaded() {
        // The `tea -c`/REPL pipeline compiles one fragment at a time. Its
        // loader must link a bundled pure-Python stdlib module named only from
        // a nested block too; otherwise the fragment compiles but the call
        // raises `ModuleNotFoundError` because there is no runtime compiler.
        let _env = env_lock();
        let _pythonpath = EnvVar::unset("PYTHONPATH");
        let _site = EnvVar::unset("HYDRO_SITE_PACKAGES");
        let _venv = EnvVar::unset("VIRTUAL_ENV");
        let _conda = EnvVar::unset("CONDA_PREFIX");
        let _stdlib_dir = EnvVar::unset("HYDRO_STDLIB_DIR");
        let dir = TestDir::new("session-nested-stdlib");
        let mut compiler = SessionCompiler::new(SessionOptions {
            entry: SessionEntry::Stdin,
            module_name: "__main__".to_string(),
            search_root: Some(dir.path.clone()),
        });
        let fragment = compiler
            .compile(
                "def read():\n\
                 \x20   from linecache import getline\n\
                 \x20   return getline\n",
            )
            .unwrap_or_else(|diags| panic!("unexpected diagnostics: {diags:?}"));
        assert!(
            fragment
                .initializers
                .iter()
                .any(|id| fragment.program.functions[*id as usize].name == "linecache.<module>"),
            "the bundled stdlib initializer must run: {:?}",
            fragment
                .initializers
                .iter()
                .map(|id| &fragment.program.functions[*id as usize].name)
                .collect::<Vec<_>>()
        );

        // The fragment's dependency walk must lower the appended module
        // before the entry, so the nested import binds its linked function.
        let read = fragment
            .program
            .functions
            .iter()
            .position(|function| function.name == "read")
            .expect("read function");
        let returned = fragment.program.functions[read]
            .body
            .iter()
            .rev()
            .find_map(|stmt| match &stmt.kind {
                hydro_ir::StmtKind::Return(Some(expr)) => Some(expr),
                _ => None,
            })
            .expect("read must return the imported function");
        let hydro_ir::ExprKind::FunctionRef(id) = &returned.kind else {
            panic!(
                "the nested import must bind the linked function: {:?}",
                returned.kind
            );
        };
        assert_eq!(
            fragment.program.functions[*id as usize].name,
            "linecache.getline"
        );
    }

    #[test]
    fn deferred_import_in_a_nested_package_preloads_a_data_module() {
        // `pydantic/plugin/_schema_validator.py` imports `._loader` inside a
        // function body, and `_loader.py` binds its caches with annotated
        // assignments before defining `get_plugins`. Declaration-only
        // preloading must accept those data bindings (they perform no
        // observable work), because Hydro has no runtime compiler: leaving the
        // module deferred turns the function-level import into a guaranteed
        // `ModuleNotFoundError: No module named 'pkg._loader'`.
        let _env = env_lock();
        let dir = TestDir::new("nested-deferred-data");
        let site = dir.path.join("site");
        let project = dir.path.join("project");
        fs::create_dir_all(site.join("pkg")).expect("create site package");
        fs::create_dir_all(&project).expect("create project");
        fs::write(
            site.join("pkg").join("__init__.py"),
            "from ._schema import make\n",
        )
        .expect("write package init");
        fs::write(
            site.join("pkg").join("_schema.py"),
            "def make():\n    from ._loader import get_plugins\n    return get_plugins()\n",
        )
        .expect("write schema module");
        fs::write(
            site.join("pkg").join("_loader.py"),
            "from __future__ import annotations\n\n\
             import os\n\
             from typing import TYPE_CHECKING, Final\n\n\
             if TYPE_CHECKING:\n    from pkg import Protocol\n\n\
             GROUP: Final[str] = 'pkg'\n\
             _plugins: dict[str, object] | None = None\n\
             _loading: bool = False\n\n\
             def get_plugins():\n    return ()\n",
        )
        .expect("write loader module");
        let main = project.join("main.py");
        fs::write(&main, "from pkg import make\nprint(make())\n").expect("write entry");

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);
        assert!(
            initializer_slot(&program, "pkg._loader.<module>").is_some(),
            "the deferred loader module must be preloaded: {:?}",
            initializer_names(&program)
        );
    }

    #[test]
    fn already_linked_deferred_module_initializes_before_its_importer() {
        // The same shape, but the entry links `pkg._loader` statically. The
        // deferred stub inside `pkg._schema.make` must still be replaced by a
        // dependency edge: a runtime lookup would run while `_loader`'s
        // initializer has not registered the module yet, which is exactly the
        // `No module named 'pydantic.plugin._loader'` failure.
        let _env = env_lock();
        let dir = TestDir::new("deferred-already-linked");
        let site = dir.path.join("site");
        let project = dir.path.join("project");
        fs::create_dir_all(site.join("pkg")).expect("create site package");
        fs::create_dir_all(&project).expect("create project");
        fs::write(
            site.join("pkg").join("__init__.py"),
            "from ._schema import make\n",
        )
        .expect("write package init");
        fs::write(
            site.join("pkg").join("_schema.py"),
            "def make():\n    from ._loader import get_plugins\n    return get_plugins()\n",
        )
        .expect("write schema module");
        fs::write(
            site.join("pkg").join("_loader.py"),
            "from __future__ import annotations\n\n\
             GROUP: str = 'pkg'\n\
             _plugins: dict[str, object] | None = None\n\n\
             def get_plugins():\n    return ()\n",
        )
        .expect("write loader module");
        let main = project.join("main.py");
        fs::write(
            &main,
            "import pkg._loader\nfrom pkg import make\nprint(make())\n",
        )
        .expect("write entry");

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);
        let loader = initializer_slot(&program, "pkg._loader.<module>").unwrap_or_else(|| {
            panic!(
                "pkg._loader must be linked: {:?}",
                initializer_names(&program)
            )
        });
        let schema = initializer_slot(&program, "pkg._schema.<module>").unwrap_or_else(|| {
            panic!(
                "pkg._schema must be linked: {:?}",
                initializer_names(&program)
            )
        });
        assert!(
            loader < schema,
            "the already-linked module must initialize first: {:?}",
            initializer_names(&program)
        );

        use hydro_ir::{Callee, ExprKind};
        let make = function_id(&program, "pkg._schema.make");
        let returned = returned_expression(&program, make);
        assert!(
            matches!(
                &returned.kind,
                ExprKind::Call {
                    callee: Callee::Function(_),
                    ..
                }
            ),
            "the deferred import must bind the linked function: {:?}",
            returned.kind
        );
    }

    #[test]
    fn nested_from_import_of_a_submodule_alias_preloads_the_submodule() {
        // `pydantic/version.py` does `from ._internal import _git as git`
        // inside `version_info()`. The deferred scan records the *base*
        // package (`pkg._internal`), but the import target is the submodule
        // `pkg._internal._git`: the preload must link the submodule, or the
        // lowerer treats `_git` as a missing package attribute and rejects the
        // program (`module 'pkg._internal' does not export ...`). A second
        // nested import keeps the deferred set non-empty, which is what made
        // the fallback hide the bug in the empty case.
        let _env = env_lock();
        let dir = TestDir::new("nested-submodule-alias");
        let site = dir.path.join("site");
        let project = dir.path.join("project");
        fs::create_dir_all(site.join("pkg").join("_internal")).expect("create site package");
        fs::create_dir_all(&project).expect("create project");
        fs::write(
            site.join("pkg").join("__init__.py"),
            "from .version import VERSION\n",
        )
        .expect("write package init");
        fs::write(
            site.join("pkg").join("version.py"),
            r#"VERSION = '1.0'


def version_info() -> str:
    import definitely_missing_mod
    from ._internal import _git as git

    return git.git_revision()
"#,
        )
        .expect("write version module");
        fs::write(site.join("pkg").join("_internal").join("__init__.py"), "")
            .expect("write internal package init");
        fs::write(
            site.join("pkg").join("_internal").join("_git.py"),
            r#""""Git helpers."""

from __future__ import annotations

import subprocess
from pathlib import Path


def git_revision() -> str:
    return 'rev'
"#,
        )
        .expect("write _git module");
        let main = project.join("main.py");
        fs::write(
            &main,
            "import pkg.version\nprint(pkg.version.version_info())\n",
        )
        .expect("write entry");

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);
        let git = initializer_slot(&program, "pkg._internal._git.<module>").unwrap_or_else(|| {
            panic!(
                "the aliased submodule must be linked: {:?}",
                initializer_names(&program)
            )
        });
        let version = initializer_slot(&program, "pkg.version.<module>").unwrap_or_else(|| {
            panic!(
                "pkg.version must be linked: {:?}",
                initializer_names(&program)
            )
        });
        assert!(
            git < version,
            "the submodule must initialize before its importer: {:?}",
            initializer_names(&program)
        );

        // The call binds through the linked submodule, never the runtime
        // import stub.
        use hydro_ir::{Callee, ExprKind};
        let info = function_id(&program, "pkg.version.version_info");
        let returned = returned_expression(&program, info);
        let linked = match &returned.kind {
            ExprKind::Call {
                callee: Callee::Function(_),
                ..
            } => true,
            ExprKind::Call {
                callee: Callee::Extension { .. },
                ..
            } => false,
            ExprKind::IndirectCall { callee, .. } => matches!(
                &callee.kind,
                ExprKind::ModuleAttr { module, name }
                    if module == "pkg._internal._git" && name == "git_revision"
            ),
            _ => false,
        };
        assert!(
            linked,
            "`git.git_revision()` must bind the linked submodule: {:?}",
            returned.kind
        );
    }

    #[test]
    fn nested_from_import_preloads_a_taken_static_branch_module() {
        // `pydantic/deprecated/parse.py` binds a warning alias under
        // `if not TYPE_CHECKING:` before defining its API. The branch is
        // statically taken and the body is declaration-only, so the deferred
        // preload must enter it and link the module; otherwise
        // `from .deprecated import parse` in `pydantic/main.py` has no target.
        let _env = env_lock();
        let dir = TestDir::new("taken-branch-preload");
        let site = dir.path.join("site");
        let project = dir.path.join("project");
        fs::create_dir_all(site.join("pkg").join("deprecated")).expect("create site package");
        fs::create_dir_all(&project).expect("create project");
        fs::write(
            site.join("pkg").join("__init__.py"),
            "from .main import run\n",
        )
        .expect("write package init");
        fs::write(
            site.join("pkg").join("main.py"),
            "def run():\n\
             \x20   import definitely_missing_mod\n\
             \x20   from .deprecated import parse\n\
             \x20   return parse.load_file()\n",
        )
        .expect("write main module");
        fs::write(site.join("pkg").join("deprecated").join("__init__.py"), "")
            .expect("write deprecated package init");
        fs::write(
            site.join("pkg").join("deprecated").join("parse.py"),
            r#""""Deprecated parse helpers."""

from __future__ import annotations

import os
from typing import TYPE_CHECKING

if not TYPE_CHECKING:
    FLAG = 1


def load_file():
    return os.getpid()
"#,
        )
        .expect("write parse module");
        let main = project.join("main.py");
        fs::write(&main, "import pkg\nprint(pkg.run())\n").expect("write entry");

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);
        let parse =
            initializer_slot(&program, "pkg.deprecated.parse.<module>").unwrap_or_else(|| {
                panic!(
                    "the taken-branch module must be preloaded: {:?}",
                    initializer_names(&program)
                )
            });
        let run = initializer_slot(&program, "pkg.main.<module>").unwrap_or_else(|| {
            panic!("pkg.main must be linked: {:?}", initializer_names(&program))
        });
        assert!(
            parse < run,
            "the submodule must initialize before its importer: {:?}",
            initializer_names(&program)
        );
    }

    #[test]
    fn nested_from_import_of_an_unloadable_submodule_stays_deferred() {
        // When the member names a real submodule that the preload cannot link
        // (executable module-level code), the binding must stay a deferred
        // submodule stub instead of becoming an "does not export" error. The
        // base package is linked, so only the submodule's own deferred record
        // can authorise the runtime binding.
        let _env = env_lock();
        let dir = TestDir::new("deferred-submodule-fallback");
        let site = dir.path.join("site");
        let project = dir.path.join("project");
        fs::create_dir_all(site.join("pkg").join("deprecated")).expect("create site package");
        fs::create_dir_all(&project).expect("create project");
        fs::write(
            site.join("pkg").join("__init__.py"),
            "from .main import run\n",
        )
        .expect("write package init");
        fs::write(
            site.join("pkg").join("main.py"),
            "def run():\n\
             \x20   import definitely_missing_mod\n\
             \x20   from .deprecated import parse\n\
             \x20   return parse.load_file()\n",
        )
        .expect("write main module");
        fs::write(site.join("pkg").join("deprecated").join("__init__.py"), "")
            .expect("write deprecated package init");
        fs::write(
            site.join("pkg").join("deprecated").join("parse.py"),
            "import os\n\n\
             print('module side effect')\n\n\
             def load_file():\n    return os.getpid()\n",
        )
        .expect("write unloadable parse module");
        let main = project.join("main.py");
        fs::write(&main, "import pkg\nprint(pkg.run())\n").expect("write entry");

        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        // The program must compile: the alias binds the deferred submodule
        // stub, not a missing package attribute.
        let program = program(&main);
        assert!(
            initializer_slot(&program, "pkg.deprecated.parse.<module>").is_none(),
            "an executable module body must stay deferred: {:?}",
            initializer_names(&program)
        );
    }

    #[test]
    fn subpackage_relative_extension_import_resolves_from_the_package_root() {
        // `from ._native import value` inside `pkg/sub/mod.py` names the
        // absolute module `pkg.sub._native`, and the artifact lives next to
        // the source (`pkg/sub/_native.abi3.so`). The source-relative scan
        // would search `pkg/sub/pkg/sub/_native`, so the lookup must be
        // retried from the package root exactly like the lowerer does;
        // otherwise compilation fails with
        // `module 'pkg.sub._native' not found` before the extension is bound
        // and the extension-support pass never sees the declaration.
        let dir = TestDir::new("subpackage-extension");
        dir.add_extension("pkg/sub/_native.abi3.so");
        dir.write("pkg/__init__.py", "");
        dir.write("pkg/sub/__init__.py", "");
        dir.write("pkg/sub/mod.py", "from ._native import value\n");
        let main = dir.write("main.py", "import pkg.sub.mod\nprint('ok')\n");
        let program = program(&main);

        let extension_units = program
            .functions
            .iter()
            .filter(|function| function.name.starts_with("pkg.sub._native"))
            .count();
        assert_eq!(
            extension_units, 0,
            "a compiled extension is bound by the lowerer, not compiled into a unit"
        );
        assert!(
            initializer_slot(&program, "pkg.sub.mod.<module>").is_some(),
            "the subpackage module must compile"
        );
    }

    #[test]
    fn extension_support_modules_initialize_before_the_extension_importer() {
        // A compiled extension imports Python modules from its own package
        // while it initializes, and no source statement names them. They must
        // be linked and initialized before the unit that loads the extension.
        let dir = TestDir::new("extension-support");
        dir.add_extension("pkg/_core/_multiarray_umath.abi3.so");
        dir.write("pkg/__init__.py", "from . import _core\n");
        dir.write(
            "pkg/exceptions.py",
            "__all__ = [\"AxisError\"]\n\nclass AxisError(Exception):\n    pass\n",
        );
        dir.write("pkg/_core/__init__.py", "from . import umath\n");
        dir.write("pkg/_core/umath.py", "from ._multiarray_umath import *\n");
        dir.write(
            "pkg/_core/_exceptions.py",
            "__all__ = [\"AxisError\"]\n\nclass AxisError(Exception):\n    pass\n",
        );
        let main = dir.write("main.py", "import pkg\nprint('ok')\n");
        let program = program(&main);

        let names: Vec<&str> = program
            .initializers
            .iter()
            .map(|id| program.functions[*id as usize].name.as_str())
            .collect();
        let umath = initializer_slot(&program, "pkg._core.umath.<module>")
            .unwrap_or_else(|| panic!("umath must be an initializer: {names:?}"));
        let support = initializer_slot(&program, "pkg._core._exceptions.<module>")
            .unwrap_or_else(|| panic!("extension support module must be linked: {names:?}"));
        let sibling = initializer_slot(&program, "pkg.exceptions.<module>")
            .unwrap_or_else(|| panic!("package sibling must be linked: {names:?}"));
        assert!(
            support < umath,
            "support module must initialize before the extension importer: {names:?}"
        );
        assert!(
            sibling < umath,
            "package sibling must initialize before the extension importer: {names:?}"
        );
    }

    #[test]
    fn stdlib_modules_named_by_an_extension_are_linked() {
        // `tree_sitter._binding` runs `PyImport_ImportModule("enum")` and reads
        // `IntEnum` while it initializes; no source statement names either.
        let _env = env_lock();
        let dir = TestDir::new("extension-stdlib");
        dir.add_extension("pkg/_native.abi3.so");
        // `string` is an ordinary word: no member of the module goes with it.
        fs::write(
            dir.path.join("pkg/_native.abi3.so"),
            b"\x7fELF\0PyImport_ImportModule\0enum\0IntEnum\0string\0this\0d\0no such module\0",
        )
        .expect("write extension strings");
        // A tree-sitter grammar: these are its keywords, it imports nothing.
        dir.add_extension("pkg/_grammar.abi3.so");
        fs::write(
            dir.path.join("pkg/_grammar.abi3.so"),
            b"\x7fELF\0PyModuleDef_Init\0fractions\0Fraction\0",
        )
        .expect("write grammar strings");
        dir.write(
            "pkg/__init__.py",
            "from ._native import value\nfrom ._grammar import language\n",
        );
        let main = dir.write("main.py", "import pkg\nprint('ok')\n");
        let program = program(&main);

        let names = initializer_names(&program);
        let linked = initializer_slot(&program, "enum.<module>")
            .unwrap_or_else(|| panic!("enum must be linked: {names:?}"));
        let importer = initializer_slot(&program, "pkg.<module>")
            .unwrap_or_else(|| panic!("pkg must be linked: {names:?}"));
        assert!(linked < importer, "{names:?}");
        for module in ["string", "this", "fractions"] {
            assert!(
                initializer_slot(&program, &format!("{module}.<module>")).is_none(),
                "{names:?}"
            );
        }
    }

    #[test]
    fn dynamic_preload_and_extension_support_keep_unit_indices_disjoint() {
        // Regression: the deferred-site preload runs first and moves the entry
        // unit to the end. The extension-support pass then used to receive the
        // entry's stale index, take an already-consumed slot and panic with
        // `old unit` inside `reorder_preloaded` (reproduced by NumPy). One
        // package carries all three triggers: a dynamic-import literal, a
        // compiled extension with a support sibling, and a nested import of a
        // site module, so both preload passes run and reorder.
        let _env = env_lock();
        let dir = TestDir::new("preload-reorder");
        let site = dir.path.join("site");
        fs::create_dir_all(site.join("pkg")).expect("create site package");
        fs::write(
            site.join("pkg").join("__init__.py"),
            r#"from importlib import import_module

from ._native import compute

_dynamic_imports = {'Thing': (__spec__.parent, '.main')}

def helper():
    import lazy_helper
    return lazy_helper.value()

def __getattr__(name):
    if name not in _dynamic_imports:
        raise AttributeError(name)
    package, module_name = _dynamic_imports[name]
    return getattr(import_module(module_name, package=package), name)
"#,
        )
        .expect("write package init");
        fs::write(site.join("pkg").join("main.py"), "class Thing:\n    pass\n")
            .expect("write dynamic submodule");
        // A declaration-only sibling of the shared object: the
        // extension-support pass links it before the importer.
        fs::write(site.join("pkg").join("_support.py"), "SUPPORT = 1\n")
            .expect("write extension support module");
        // A nested import of a declaration-only site module: the
        // deferred-site pass links it once the import graph is complete.
        fs::write(
            site.join("lazy_helper.py"),
            "import math\n\ndef value():\n    return math.pi\n",
        )
        .expect("write nested module");
        dir.add_extension("site/pkg/_native.abi3.so");

        let main = dir.write("main.py", "from pkg import Thing\nvalue = Thing\n");
        let _guard = EnvVar::set("HYDRO_SITE_PACKAGES", site.as_os_str());
        let program = program(&main);

        let names: Vec<&str> = program
            .initializers
            .iter()
            .map(|id| program.functions[*id as usize].name.as_str())
            .collect();
        // Both preload passes insert a unit (each reordering once) and the
        // dynamic literal compiles a third. Old and new unit indices partition
        // disjointly, and the order stays deterministic: the deferred module
        // before its importer, the extension support before the extension
        // importer, and the package before the dynamically dispatched module.
        assert_eq!(
            names,
            vec![
                "lazy_helper.<module>",
                "pkg._support.<module>",
                "pkg.<module>",
                "pkg.main.<module>",
            ]
        );
    }

    #[test]
    fn lazy_typing_helpers_initialize_after_the_package() {
        // NumPy's `numpy.lib` eagerly imports a helper (`api`) that imports
        // functions from a subpackage (`_linalg`), which reaches the private
        // typing helpers. Those helpers read `numpy.dtype`/`numpy.value` from
        // the package prefix at module scope, so running them before
        // `numpy/__init__.py` publishes its names raises AttributeError.
        // `_linalg` re-exports the implementation with `import *`, exactly
        // like `numpy/linalg/__init__.py`. The function-only import
        // `from ._linalg import compute` is the soft boundary: the helper can
        // still initialize before `_linalg`, while the typing chain is placed
        // after the package. Recognizing the star re-export as a callable is
        // what makes that edge soft.
        let dir = TestDir::new("late-typing-order");
        let pkg = dir.path.join("pkg");
        let lib = pkg.join("lib");
        let linalg = lib.join("_linalg");
        let typing = lib.join("_typing");
        fs::create_dir_all(&linalg).expect("create linalg package");
        fs::create_dir_all(&typing).expect("create typing package");
        fs::write(
            pkg.join("__init__.py"),
            "value = 1\nfrom .lib import HOLDER\n",
        )
        .expect("write package init");
        fs::write(lib.join("__init__.py"), "from .api import HOLDER\n").expect("write lib init");
        fs::write(
            lib.join("api.py"),
            "from ._linalg import compute\n\nHOLDER = 1\n\ndef run(value):\n    return compute(value)\n",
        )
        .expect("write api");
        fs::write(linalg.join("__init__.py"), "from ._impl import *\n").expect("write linalg init");
        fs::write(
            linalg.join("_impl.py"),
            "from pkg.lib._typing import ALIAS\n\ndef compute(value):\n    return ALIAS if value is None else value\n",
        )
        .expect("write linalg impl");
        fs::write(
            typing.join("__init__.py"),
            "from ._dtype_like import ALIAS\n",
        )
        .expect("write typing init");
        fs::write(
            typing.join("_dtype_like.py"),
            "import pkg\n\nALIAS = pkg.value\n",
        )
        .expect("write typing helper");
        let main = dir.write("main.py", "import pkg\nprint(pkg.HOLDER)\n");
        let program = program(&main);

        let names = initializer_names(&program);
        let position = |name: &str| {
            names
                .iter()
                .position(|current| *current == name)
                .unwrap_or_else(|| panic!("missing initializer '{name}': {names:?}"))
        };
        let pkg_body = position("pkg.<module>");
        let lib_body = position("pkg.lib.<module>");
        let helper = position("pkg.lib._typing._dtype_like.<module>");
        let typing_body = position("pkg.lib._typing.<module>");
        let impl_body = position("pkg.lib._linalg._impl.<module>");
        let linalg_body = position("pkg.lib._linalg.<module>");
        assert!(
            lib_body < pkg_body,
            "the package body reads a value from lib: {names:?}"
        );
        assert!(
            pkg_body < helper,
            "the typing helper reads the package prefix: {names:?}"
        );
        assert!(
            helper < typing_body && typing_body < impl_body && impl_body < linalg_body,
            "the typing chain keeps its own dependency order: {names:?}"
        );
    }

    #[test]
    fn direct_submodule_cycle_keeps_the_scan_order() {
        // A submodule imported directly by its package body keeps the existing
        // contract: it initializes before the body, because the body may read
        // the module's exports. Only a *transitive* helper of a partially
        // initialized ancestor is moved after the package.
        let dir = TestDir::new("direct-submodule-cycle");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(pkg.join("__init__.py"), "from . import sub\nvalue = 1\n")
            .expect("write package init");
        fs::write(
            pkg.join("sub.py"),
            "import pkg\n\ndef value():\n    return pkg.value\n",
        )
        .expect("write submodule");
        let main = dir.write("main.py", "import pkg\nprint(pkg.value)\n");
        let program = program(&main);

        assert_eq!(
            initializer_names(&program),
            vec!["pkg.sub.<module>", "pkg.<module>"],
            "a directly imported submodule stays before its package body"
        );
    }

    #[test]
    fn package_initializes_before_a_late_submodule_cycle() {
        // `pkg/__init__.py` defines `ZipFile` and only then imports `._path`;
        // `pkg/_path.py` subclasses `pkg.ZipFile` while initializing. CPython
        // runs the package prefix, then the submodule, then the package's last
        // import statement. Hydro runs the package body first and publishes the
        // import binding from an extra initializer segment.
        let dir = TestDir::new("deferred-cycle-order");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "class ZipFile:\n    pass\n\nfrom ._path import Path\n",
        )
        .expect("write package init");
        fs::write(
            pkg.join("_path.py"),
            "import pkg\n\nclass CompleteDirs(pkg.ZipFile):\n    pass\n\nPath = CompleteDirs\n",
        )
        .expect("write submodule");
        let main = dir.write("main.py", "import pkg\nprint(pkg.Path)\n");
        let program = program(&main);

        let names = initializer_names(&program);
        let package = names
            .iter()
            .position(|name| *name == "pkg.<module>")
            .unwrap_or_else(|| panic!("package initializer missing: {names:?}"));
        let submodule = names
            .iter()
            .position(|name| *name == "pkg._path.<module>")
            .unwrap_or_else(|| panic!("submodule initializer missing: {names:?}"));
        let imports = names
            .iter()
            .position(|name| *name == "pkg.<imports>")
            .unwrap_or_else(|| panic!("deferred binding segment missing: {names:?}"));
        assert!(
            package < submodule,
            "the package prefix runs first: {names:?}"
        );
        assert!(
            submodule < imports,
            "the deferred binding runs after _path initialized: {names:?}"
        );
    }

    #[test]
    fn a_package_reading_the_imported_value_keeps_the_submodule_first() {
        // `Path` is read while the package initializes, so its binding cannot
        // move after the submodule: keep the established dependency order.
        let dir = TestDir::new("deferred-cycle-read");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "from ._path import Path\nVALUE = Path\n\nclass ZipFile:\n    pass\n",
        )
        .expect("write package init");
        fs::write(
            pkg.join("_path.py"),
            "import pkg\n\nclass CompleteDirs(pkg.ZipFile):\n    pass\n\nPath = CompleteDirs\n",
        )
        .expect("write submodule");
        let main = dir.write("main.py", "import pkg\nprint(pkg.VALUE)\n");
        let program = program(&main);

        assert_eq!(
            initializer_names(&program),
            vec!["pkg._path.<module>", "pkg.<module>"],
            "a module-body read of the binding keeps the dependency order"
        );
    }

    #[test]
    fn class_body_import_links_a_user_module() {
        // A class body executes during module initialization, so its import is
        // an ordinary dependency (`email.message` imports `email.iterators` in
        // its `Message` class body).
        let dir = TestDir::new("class-body-import-link");
        let pkg = dir.path.join("pkg");
        fs::create_dir_all(&pkg).expect("create package");
        fs::write(
            pkg.join("__init__.py"),
            "class Message:\n    from .helper import walk\n",
        )
        .expect("write package init");
        fs::write(pkg.join("helper.py"), "def walk(self):\n    return 1\n").expect("write helper");
        let main = dir.write("main.py", "import pkg\nprint(pkg.Message.walk)\n");
        let program = program(&main);

        assert!(
            initializer_names(&program).contains(&"pkg.helper.<module>"),
            "a class-body import must link its module: {:?}",
            initializer_names(&program)
        );
    }

    // ------------------------------------------------------------------
    // Hydro semantics: mode plumbing and layer checks
    // ------------------------------------------------------------------

    fn hydro_options() -> CompileOptions {
        CompileOptions {
            types: TypeMode::None,
            semantics: SemanticsMode::HydroNative,
            graph: false,
            prune: true,
        }
    }

    fn python_options() -> CompileOptions {
        CompileOptions {
            types: TypeMode::None,
            semantics: SemanticsMode::PythonCompatible,
            graph: false,
            prune: true,
        }
    }

    #[test]
    fn python_compatible_mode_keeps_the_default_pipeline_output() {
        let dir = TestDir::new("semantics-default-output");
        dir.write("helper.py", "def value() -> int:\n    return 1\n");
        let main = dir.write(
            "main.py",
            "from helper import value\n\ndef read() -> int:\n    return value()\n\nprint(read())\n",
        );
        let default = program(&main);
        let explicit =
            check_file_with_options(&main, &python_options()).expect("python-compatible compile");
        assert_eq!(
            format!("{default:?}"),
            format!("{explicit:?}"),
            "the default pipeline must not change"
        );
    }

    #[test]
    fn composables_and_def_in_executors_compile_without_the_option() {
        let dir = TestDir::new("semantics-disabled");
        dir.write(
            "composables/greeting.py",
            "def greeting() -> str:\n    return 'hi'\n",
        );
        let main = dir.write(
            "executors/main.py",
            "def main() -> int:\n    return 1\n\nprint(main())\n",
        );
        let program = program(&main);
        assert!(!program.functions.is_empty());
        let options = check_file_with_options(&main, &python_options()).expect("unchanged");
        assert_eq!(
            format!("{program:?}"),
            format!("{options:?}"),
            "a composables/ directory and a def in executors/ are ordinary Python"
        );
    }

    #[test]
    fn hydro_mode_accepts_the_layout_and_activates_through_hydro_toml() {
        let dir = TestDir::new("semantics-activated");
        dir.write(
            "hydro.toml",
            "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n",
        );
        dir.write(
            "composables/greeting.py",
            "def greeting(name: str) -> str:\n    return 'Hi ' + name\n",
        );
        let main = dir.write("executors/main.py", "print(run greeting('Hydro'))\n");
        // `check_file_resolved` reads hydro.toml; the explicit options entry
        // point is exercised below. Neither calls `check_file` (default mode).
        let options = hydro_options();
        let _ = check_file_with_options(&main, &options).expect("hydro mode accepts the layout");
        let _ = check_file_resolved(&main);
        assert!(dir.path.join(".hydro/graphs/dependencies.json").is_file());
    }

    #[test]
    fn hydro_mode_reports_def_placement_and_still_writes_the_graph() {
        let dir = TestDir::new("semantics-placement");
        dir.write(
            "hydro.toml",
            "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n",
        );
        let main = dir.write("executors/main.py", "print('hi')\n");
        for role in ["connectors", "api"] {
            dir.write(
                &format!("{role}/bad.py"),
                "def helper() -> int:\n    return 1\n",
            );
        }
        let diagnostics =
            check_file_with_options(&main, &hydro_options()).expect_err("def outside composables");
        let placement: Vec<&Diagnostic> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == layers::layer_codes::PLACEMENT)
            .collect();
        assert_eq!(placement.len(), 2, "{diagnostics:?}");
        assert!(
            dir.path.join(".hydro/graphs/dependencies.json").is_file(),
            "the graph is produced for violations too"
        );
    }

    #[test]
    fn hydro_mode_reports_layer_violations_and_cycles() {
        let dir = TestDir::new("semantics-layers");
        dir.write(
            "hydro.toml",
            "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n",
        );
        let main = dir.write("main.py", "print('hi')\n");
        dir.write(
            "composables/a.py",
            "from executors import main\n\ndef a() -> int:\n    return 1\n",
        );
        dir.write(
            "executors/main.py",
            "from composables.a import a\n\nprint(a())\n",
        );
        let diagnostics =
            check_file_with_options(&main, &hydro_options()).expect_err("layer violation");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layers::layer_codes::LAYER
                    && diagnostic.message.contains("composables")
                    && diagnostic.message.contains("executors")),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layers::layer_codes::CYCLE),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.line > 0
                    && diagnostic.file.contains("composables/a.py")),
            "a cycle keeps file:line: {diagnostics:?}"
        );
    }

    #[test]
    fn hydro_toml_key_activates_the_checker_without_the_flag() {
        let dir = TestDir::new("semantics-toml-activation");
        dir.write(
            "hydro.toml",
            "[project]\nname = \"demo\"\nsemantics = \"hydro\"\n",
        );
        let main = dir.write("main.py", "print('hi')\n");
        dir.write("connectors/bad.py", "def helper() -> int:\n    return 1\n");
        let options = CompileOptions {
            types: TypeMode::None,
            ..CompileOptions::default()
        };
        let diagnostics = check_file_with_options(&main, &options)
            .expect_err("hydro.toml activates the layer checker");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layers::layer_codes::PLACEMENT),
            "{diagnostics:?}"
        );
        let diagnostics =
            check_file_resolved(&main).expect_err("check_file_resolved reads hydro.toml");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layers::layer_codes::PLACEMENT),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn hydro_toml_without_the_key_does_not_activate_the_mode() {
        let dir = TestDir::new("semantics-not-activated");
        dir.write("hydro.toml", "[project]\nname = \"demo\"\n");
        dir.write(
            "composables/greeting.py",
            "def greeting() -> str:\n    return 'hi'\n",
        );
        let main = dir.write(
            "executors/main.py",
            "def main() -> int:\n    return 1\n\nprint(main())\n",
        );
        check_file_with_options(&main, &python_options()).expect("no activation");
        let discovered = config::discover(&main).expect("discover").expect("config");
        assert_eq!(
            discovered.config.semantics, None,
            "the file alone activates nothing"
        );
    }
}
