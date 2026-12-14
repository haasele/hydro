//! Composable discovery, signatures and `run` resolution (HS2).
//!
//! The registry reads the `composables/` tree statically. Function bodies are
//! parsed but never executed; only the top-level signatures are kept. Addresses
//! are `<path>.<function>`, with the shorthand `<path>` when a file defines a
//! function named like the file. Functions (and path components) starting with
//! `_` are private and never addressable.
//!
//! `run` expressions and decorator references are rewritten to ordinary
//! imported function calls. The generated import is appended to the module
//! body, which means the existing loader, type checker, interpreter and codegen
//! see a normal program: no IR or ABI change is needed. The import alias carries
//! the original address span, so diagnostics stay precise.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rustpython_parser::ast::{self, Ranged, Visitor};
use rustpython_parser::text_size::TextRange;

use crate::diag::Diagnostic;
use crate::run_syntax::RunSyntax;
use crate::strict::TypeMode;

/// Project-semantics diagnostics for composables and `run`.
pub const COMPOSABLE: &str = "HYD0403";

/// Binding kind of one composable parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    PosOnly,
    Positional,
    VarArg,
    KwOnly,
    KwArg,
}

/// One statically read parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub kind: ParamKind,
    pub has_default: bool,
    pub annotation: Option<String>,
}

/// A composable's signature, read without executing its body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signature {
    pub params: Vec<Param>,
    pub return_annotation: Option<String>,
}

/// One addressable composable function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Composable {
    pub address: String,
    pub module: String,
    pub function: String,
    pub signature: Signature,
    pub file: PathBuf,
    /// Defined under `composables/decorators/`; usable as `@decorators.x`.
    pub decorator: bool,
}

/// Why an address could not be resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    UnknownNamespace(String),
    UnknownAddress(String),
    Private(String),
    Ambiguous(String),
}

/// The statically discovered composable namespace.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    root: PathBuf,
    entries: BTreeMap<String, Composable>,
    ambiguous: HashSet<String>,
    namespaces: HashSet<String>,
}

impl Registry {
    /// Discovers every `.py` file below `<root>/composables/`.
    ///
    /// A missing directory is an empty registry. Files that fail to parse are
    /// skipped: the ordinary compile of that module reports the syntax error at
    /// the point where it is imported.
    pub fn discover(root: &Path) -> Registry {
        let mut registry = Registry {
            root: root.to_path_buf(),
            ..Registry::default()
        };
        let directory = root.join("composables");
        let mut files = Vec::new();
        collect_python_files(&directory, &mut files);
        files.sort();
        for path in files {
            let Ok(relative) = path.strip_prefix(&directory) else {
                continue;
            };
            registry.register_file(root, &path, relative);
        }
        registry
    }

    fn register_file(&mut self, _root: &Path, path: &Path, relative: &Path) {
        let Ok(source) = fs::read_to_string(path) else {
            return;
        };
        let display = path.to_string_lossy().into_owned();
        let (module_ast, _templates, syntax) =
            match crate::run_syntax::parse_hydro_module(&source, &display) {
                Ok(parsed) => parsed,
                Err(_) => return,
            };
        let mut parts: Vec<String> = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect();
        let last = parts.last().cloned().unwrap_or_default();
        let Some(stem) = last.strip_suffix(".py") else {
            return;
        };
        parts.pop();
        if stem != "__init__" {
            parts.push(stem.to_string());
        }
        if parts.is_empty() {
            return;
        }
        let base = parts.join(".");
        if parts.iter().any(|part| part.contains('-')) {
            // The layer checker owns the hyphen diagnostic; the address is not
            // usable, so it is not registered.
            return;
        }
        for length in 1..=parts.len() {
            self.namespaces.insert(parts[..length].join("."));
        }
        let module = format!("composables.{base}");
        let decorator = parts.first().is_some_and(|part| part == "decorators");
        let file_name = parts.last().cloned().unwrap_or_default();
        for function in module_functions(&module_ast) {
            let name = function.name.to_string();
            if name.starts_with('_') {
                continue;
            }
            // `run name():` is always file-local. Its rewritten definition is
            // present in the AST but never becomes a composable address.
            if syntax
                .def_offsets
                .contains(&usize::from(function.range.start()))
            {
                continue;
            }
            let signature = read_signature(&function, &source);
            let entry = Composable {
                address: String::new(),
                module: module.clone(),
                function: name.clone(),
                signature,
                file: path.to_path_buf(),
                decorator,
            };
            self.insert(format!("{base}.{name}"), entry.clone());
            if name == file_name {
                self.insert(base.clone(), entry);
            }
        }
    }

    #[allow(clippy::collapsible_if)]
    fn insert(&mut self, address: String, mut entry: Composable) {
        entry.address = address.clone();
        if self.entries.contains_key(&address) {
            // The same address is never inserted twice on purpose, not even
            // by one file: a repeated definition is just as ambiguous as two
            // files claiming the same name.
            self.ambiguous.insert(address);
            return;
        }
        self.entries.insert(address, entry);
    }

    /// Resolves one address to its composable.
    pub fn resolve(&self, address: &str) -> Result<&Composable, ResolveError> {
        if self.ambiguous.contains(address) {
            return Err(ResolveError::Ambiguous(address.to_string()));
        }
        if address.split('.').any(|part| part.starts_with('_')) {
            return Err(ResolveError::Private(address.to_string()));
        }
        if let Some(entry) = self.entries.get(address) {
            return Ok(entry);
        }
        let mut prefix = String::new();
        let parts: Vec<&str> = address.split('.').collect();
        for (index, part) in parts.iter().enumerate() {
            if !prefix.is_empty() {
                prefix.push('.');
            }
            prefix.push_str(part);
            if self.namespaces.contains(&prefix) || self.entries.contains_key(&prefix) {
                continue;
            }
            // The first missing path component is a namespace error; a known
            // namespace with an unknown final function is an address error.
            if index == 0 {
                return Err(ResolveError::UnknownNamespace(prefix));
            }
            return Err(ResolveError::UnknownAddress(address.to_string()));
        }
        Err(ResolveError::UnknownAddress(address.to_string()))
    }

    /// Resolves a decorator address, which must live under `decorators/`.
    pub fn resolve_decorator(&self, address: &str) -> Result<&Composable, ResolveError> {
        let entry = self.resolve(address)?;
        if entry.decorator {
            Ok(entry)
        } else {
            Err(ResolveError::UnknownAddress(address.to_string()))
        }
    }

    /// Whether `prefix` names at least one composable namespace.
    pub fn has_namespace(&self, prefix: &str) -> bool {
        self.namespaces.contains(prefix)
    }

    /// The project root this registry belongs to.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Number of addressable entries (used by tests).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn collect_python_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "__pycache__" || name.starts_with('.'))
            {
                continue;
            }
            collect_python_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "py") {
            files.push(path);
        }
    }
}

fn module_functions(module: &rustpython_parser::ast::ModModule) -> Vec<ast::StmtFunctionDef> {
    let mut functions = Vec::new();
    for statement in &module.body {
        if let ast::Stmt::FunctionDef(function) = statement {
            functions.push(function.clone());
        }
    }
    functions
}

fn read_signature(function: &ast::StmtFunctionDef, source: &str) -> Signature {
    let mut params = Vec::new();
    let args = &function.args;
    for argument in &args.posonlyargs {
        params.push(read_param(argument, ParamKind::PosOnly, source));
    }
    for argument in &args.args {
        params.push(read_param(argument, ParamKind::Positional, source));
    }
    if let Some(vararg) = &args.vararg {
        params.push(Param {
            name: vararg.arg.to_string(),
            kind: ParamKind::VarArg,
            has_default: false,
            annotation: vararg
                .annotation
                .as_ref()
                .map(|annotation| annotation_text(annotation, source)),
        });
    }
    for argument in &args.kwonlyargs {
        params.push(read_param(argument, ParamKind::KwOnly, source));
    }
    if let Some(kwarg) = &args.kwarg {
        params.push(Param {
            name: kwarg.arg.to_string(),
            kind: ParamKind::KwArg,
            has_default: false,
            annotation: kwarg
                .annotation
                .as_ref()
                .map(|annotation| annotation_text(annotation, source)),
        });
    }
    Signature {
        params,
        return_annotation: function
            .returns
            .as_ref()
            .map(|annotation| annotation_text(annotation, source)),
    }
}

fn read_param(argument: &ast::ArgWithDefault, kind: ParamKind, source: &str) -> Param {
    Param {
        name: argument.def.arg.to_string(),
        kind,
        has_default: argument.default.is_some(),
        annotation: argument
            .def
            .annotation
            .as_ref()
            .map(|annotation| annotation_text(annotation, source)),
    }
}

fn annotation_text(annotation: &ast::Expr, source: &str) -> String {
    let range = annotation.range();
    source
        .get(usize::from(range.start())..usize::from(range.end()))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Per-module result of the `run` preparation pass.
#[derive(Clone, Debug, Default)]
pub struct HydroModule {
    /// Byte offset of a run expression -> generated import alias.
    pub run_calls: HashMap<usize, String>,
    /// Names declared by `run name():`, in source order.
    pub run_def_names: Vec<String>,
    /// Start offsets of the rewritten `run name():` definitions.
    pub run_def_offsets: HashSet<usize>,
}

/// Resolves `run`, decorators and composable imports for one parsed module and
/// injects the ordinary imports that make the calls statically linkable.
#[allow(clippy::too_many_arguments)]
pub fn prepare_module(
    module: &mut ast::ModModule,
    source: &str,
    filename: &str,
    syntax: &RunSyntax,
    registry: &Registry,
    types: TypeMode,
    is_composable_file: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> HydroModule {
    let mut info = HydroModule::default();
    inject_run_calls(&mut module.body, syntax, &mut info);
    let (module_name, package) =
        module_identity(registry.root(), Path::new(filename), is_composable_file);
    check_composable_imports(
        module,
        source,
        filename,
        &module_name,
        &package,
        diagnostics,
    );

    let mut collector = Collector::new(&syntax.expr_offsets);
    for statement in &module.body {
        collector.visit_stmt(statement.clone());
    }
    let mut aliases = AliasGenerator::default();
    let mut imports: Vec<ast::Stmt> = Vec::new();
    for (start, value) in collector.run_exprs {
        let Some(call) = run_call(&value) else {
            diagnostics.push(
                error(
                    source,
                    filename,
                    value.range(),
                    "`run` must be followed by a composable call",
                )
                .with_help("write `run namespace.function(args...)`"),
            );
            continue;
        };
        let Some((address, span)) = address_of(&call.func) else {
            diagnostics.push(
                error(
                    source,
                    filename,
                    call.func.range(),
                    "invalid composable address in `run`",
                )
                .with_help("use a dotted name such as `network.reuse_tcp.connect`"),
            );
            continue;
        };
        match registry.resolve(&address) {
            Ok(composable) => {
                validate_call(composable, call, source, filename, types, diagnostics);
                let alias = aliases.next("run");
                info.run_calls.insert(start, alias.clone());
                imports.push(alias_import(composable, &alias, span));
            }
            Err(error) => diagnostics.push(resolve_error(source, filename, span, &address, error)),
        }
    }

    rewrite_decorators(
        &mut module.body,
        source,
        filename,
        registry,
        &mut aliases,
        &mut imports,
        diagnostics,
    );
    // The injected imports must be bound before the first decorator or run
    // call executes. Their spans stay at the original source position, so this
    // reorder never affects diagnostics; the insertion point keeps the module
    // docstring first and every `from __future__` import directly after it.
    let index = import_insert_index(&module.body);
    let tail = module.body.split_off(index);
    module.body.extend(imports);
    module.body.extend(tail);
    info
}

#[allow(clippy::collapsible_if)]
fn import_insert_index(body: &[ast::Stmt]) -> usize {
    let mut index = 0;
    if let Some(ast::Stmt::Expr(statement)) = body.first() {
        if matches!(&*statement.value, ast::Expr::Constant(constant) if matches!(constant.value, ast::Constant::Str(_)))
        {
            index = 1;
        }
    }
    while let Some(ast::Stmt::ImportFrom(import)) = body.get(index) {
        if import.level.is_none()
            && import
                .module
                .as_ref()
                .is_some_and(|module| module == "__future__")
        {
            index += 1;
        } else {
            break;
        }
    }
    index
}

/// The leftmost call of the postfix chain that starts a `run` expression.
///
/// `run f()` is the common form, but `run f().field` and `run f()[0]` run the
/// call and then continue with the ordinary attribute/subscript syntax.
fn run_call(value: &ast::Expr) -> Option<&ast::ExprCall> {
    match value {
        ast::Expr::Call(call) => run_call(&call.func).or(Some(call)),
        ast::Expr::Attribute(attribute) => run_call(&attribute.value),
        ast::Expr::Subscript(subscript) => run_call(&subscript.value),
        _ => None,
    }
}

fn address_of(expr: &ast::Expr) -> Option<(String, TextRange)> {
    match expr {
        ast::Expr::Name(name) => Some((name.id.to_string(), name.range)),
        ast::Expr::Attribute(attribute) => {
            let (prefix, _) = address_of(&attribute.value)?;
            Some((format!("{prefix}.{}", attribute.attr), attribute.range))
        }
        _ => None,
    }
}

fn resolve_error(
    source: &str,
    filename: &str,
    span: TextRange,
    address: &str,
    failure: ResolveError,
) -> Diagnostic {
    let (message, help) = match failure {
        ResolveError::UnknownNamespace(namespace) => (
            format!("unknown composable namespace `{namespace}`"),
            "declare the function in `composables/`; `run name():` functions are file-local"
                .to_string(),
        ),
        ResolveError::UnknownAddress(_) => (
            format!("unknown composable `{address}`"),
            "write a composable in `composables/`; `run name():` functions are file-local"
                .to_string(),
        ),
        ResolveError::Private(_) => (
            format!("composable `{address}` is private to its file"),
            "names starting with `_` are private; call a public composable instead".to_string(),
        ),
        ResolveError::Ambiguous(_) => (
            format!("composable address `{address}` is ambiguous"),
            "rename one of the functions or files; ambiguous addresses are never resolved randomly"
                .to_string(),
        ),
    };
    error(source, filename, span, message).with_help(help)
}

fn error(source: &str, filename: &str, span: TextRange, message: impl Into<String>) -> Diagnostic {
    let (line, col, end_col) = crate::run_syntax::range_span(source, span);
    Diagnostic::new(filename, line, col, message)
        .with_code(COMPOSABLE)
        .with_span(end_col)
}

fn alias_import(composable: &Composable, alias: &str, span: TextRange) -> ast::Stmt {
    ast::Stmt::ImportFrom(ast::StmtImportFrom {
        range: span,
        module: Some(ast::Identifier::new(composable.module.clone())),
        names: vec![ast::Alias {
            range: span,
            name: ast::Identifier::new(composable.function.clone()),
            asname: Some(ast::Identifier::new(alias.to_string())),
        }],
        level: None,
    })
}

#[derive(Default)]
struct AliasGenerator {
    run: u32,
    decorator: u32,
}

impl AliasGenerator {
    fn next(&mut self, kind: &str) -> String {
        if kind == "run" {
            let alias = format!("__hydro_run_{}", self.run);
            self.run += 1;
            alias
        } else {
            let alias = format!("__hydro_decorator_{}", self.decorator);
            self.decorator += 1;
            alias
        }
    }
}

/// Statically binds a `run` call against the composable signature.
///
/// Arity and keyword binding are always checked: an unknown keyword, a missing
/// required parameter or too many positional arguments is a compile error, not
/// a runtime `TypeError`. In `strict`/`implied` mode a literal argument is also
/// checked against a simple annotation (`int`, `str`, `float`, `bool`,
/// `bytes`).
fn validate_call(
    composable: &Composable,
    call: &ast::ExprCall,
    source: &str,
    filename: &str,
    types: TypeMode,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let signature = &composable.signature;
    let params = &signature.params;
    let vararg = params
        .iter()
        .position(|param| param.kind == ParamKind::VarArg);
    let kwarg = params
        .iter()
        .position(|param| param.kind == ParamKind::KwArg);
    let positional: Vec<usize> = params
        .iter()
        .enumerate()
        .filter(|(_, param)| matches!(param.kind, ParamKind::PosOnly | ParamKind::Positional))
        .map(|(index, _)| index)
        .collect();

    let mut bound = vec![false; params.len()];
    let mut dynamic = false;
    for (position, argument) in call.args.iter().enumerate() {
        if matches!(argument, ast::Expr::Starred(_)) {
            dynamic = true;
            continue;
        }
        if let Some(&slot) = positional.get(position) {
            bound[slot] = true;
            if types != TypeMode::None {
                check_literal_type(&params[slot], argument, source, filename, diagnostics);
            }
        } else if vararg.is_none() {
            diagnostics.push(
                error(
                    source,
                    filename,
                    call.range,
                    format!(
                        "`{}`() takes {} positional argument(s) but {} were given",
                        composable.address,
                        positional.len(),
                        position + 1
                    ),
                )
                .with_help("check the composable signature"),
            );
            return;
        }
    }

    for keyword in &call.keywords {
        let Some(name) = keyword.arg.as_ref() else {
            dynamic = true;
            continue;
        };
        let slot = params.iter().position(|param| {
            param.name == name.as_str()
                && !matches!(
                    param.kind,
                    ParamKind::PosOnly | ParamKind::VarArg | ParamKind::KwArg
                )
        });
        match slot {
            Some(index) => {
                if bound[index] {
                    diagnostics.push(
                        error(
                            source,
                            filename,
                            keyword.range,
                            format!(
                                "`{}`() got multiple values for argument '{name}'",
                                composable.address
                            ),
                        )
                        .with_help("remove the duplicate positional or keyword argument"),
                    );
                    return;
                }
                bound[index] = true;
                if types != TypeMode::None {
                    check_literal_type(
                        &params[index],
                        &keyword.value,
                        source,
                        filename,
                        diagnostics,
                    );
                }
            }
            None if kwarg.is_some() => {}
            None => {
                diagnostics.push(
                    error(
                        source,
                        filename,
                        keyword.range,
                        format!(
                            "`{}`() got an unexpected keyword argument '{name}'",
                            composable.address
                        ),
                    )
                    .with_help("check the composable signature"),
                );
                return;
            }
        }
    }

    if dynamic {
        // A `*`/`**` operand is bound by the runtime binder.
        return;
    }
    let mut missing = Vec::new();
    for (index, param) in params.iter().enumerate() {
        if bound[index] || param.has_default {
            continue;
        }
        if matches!(param.kind, ParamKind::VarArg | ParamKind::KwArg) {
            continue;
        }
        missing.push(param.name.clone());
    }
    if !missing.is_empty() {
        diagnostics.push(
            error(
                source,
                filename,
                call.range,
                format!(
                    "`{}`() missing required argument(s): {}",
                    composable.address,
                    missing.join(", ")
                ),
            )
            .with_help("pass every required parameter"),
        );
    }
}

fn check_literal_type(
    param: &Param,
    argument: &ast::Expr,
    source: &str,
    filename: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(annotation) = &param.annotation else {
        return;
    };
    let Some(expected) = simple_annotation(annotation) else {
        return;
    };
    let ast::Expr::Constant(constant) = argument else {
        return;
    };
    let ok = matches!(
        (expected, &constant.value),
        ("int", ast::Constant::Int(_) | ast::Constant::Bool(_))
            | ("bool", ast::Constant::Bool(_))
            // PEP 484 accepts an integer literal where a float is declared.
            | ("float", ast::Constant::Float(_) | ast::Constant::Int(_) | ast::Constant::Bool(_))
            | ("str", ast::Constant::Str(_))
            | ("bytes", ast::Constant::Bytes(_))
            | ("None", ast::Constant::None)
    );
    if !ok {
        diagnostics.push(
            error(
                source,
                filename,
                argument.range(),
                format!(
                    "argument '{}' expects `{expected}`, got a different literal",
                    param.name
                ),
            )
            .with_help("pass a value with the annotated type"),
        );
    }
}

fn simple_annotation(annotation: &str) -> Option<&'static str> {
    match annotation.trim() {
        "int" => Some("int"),
        "bool" => Some("bool"),
        "float" => Some("float"),
        "str" => Some("str"),
        "bytes" => Some("bytes"),
        "None" => Some("None"),
        _ => None,
    }
}

fn inject_run_calls(stmts: &mut Vec<ast::Stmt>, syntax: &RunSyntax, info: &mut HydroModule) {
    let mut index = 0;
    while index < stmts.len() {
        let start = usize::from(stmts[index].range().start());
        let function = match &stmts[index] {
            ast::Stmt::FunctionDef(function) if syntax.def_offsets.contains(&start) => {
                Some((function.name.to_string(), function.range))
            }
            _ => None,
        };
        recurse_bodies(&mut stmts[index], syntax, info);
        if let Some((name, range)) = function {
            info.run_def_names.push(name.clone());
            info.run_def_offsets.insert(start);
            let call = call_stmt(&name, range);
            stmts.insert(index + 1, call);
            index += 1;
        }
        index += 1;
    }
}

fn recurse_bodies(stmt: &mut ast::Stmt, syntax: &RunSyntax, info: &mut HydroModule) {
    match stmt {
        ast::Stmt::FunctionDef(function) => inject_run_calls(&mut function.body, syntax, info),
        ast::Stmt::AsyncFunctionDef(function) => inject_run_calls(&mut function.body, syntax, info),
        ast::Stmt::ClassDef(class) => inject_run_calls(&mut class.body, syntax, info),
        ast::Stmt::If(statement) => {
            inject_run_calls(&mut statement.body, syntax, info);
            inject_run_calls(&mut statement.orelse, syntax, info);
        }
        ast::Stmt::For(statement) => {
            inject_run_calls(&mut statement.body, syntax, info);
            inject_run_calls(&mut statement.orelse, syntax, info);
        }
        ast::Stmt::AsyncFor(statement) => {
            inject_run_calls(&mut statement.body, syntax, info);
            inject_run_calls(&mut statement.orelse, syntax, info);
        }
        ast::Stmt::While(statement) => {
            inject_run_calls(&mut statement.body, syntax, info);
            inject_run_calls(&mut statement.orelse, syntax, info);
        }
        ast::Stmt::With(statement) => inject_run_calls(&mut statement.body, syntax, info),
        ast::Stmt::AsyncWith(statement) => inject_run_calls(&mut statement.body, syntax, info),
        ast::Stmt::Match(statement) => {
            for case in &mut statement.cases {
                inject_run_calls(&mut case.body, syntax, info);
            }
        }
        ast::Stmt::Try(statement) => {
            inject_run_calls(&mut statement.body, syntax, info);
            for handler in &mut statement.handlers {
                let ast::ExceptHandler::ExceptHandler(handler) = handler;
                inject_run_calls(&mut handler.body, syntax, info);
            }
            inject_run_calls(&mut statement.orelse, syntax, info);
            inject_run_calls(&mut statement.finalbody, syntax, info);
        }
        ast::Stmt::TryStar(statement) => {
            inject_run_calls(&mut statement.body, syntax, info);
            for handler in &mut statement.handlers {
                let ast::ExceptHandler::ExceptHandler(handler) = handler;
                inject_run_calls(&mut handler.body, syntax, info);
            }
            inject_run_calls(&mut statement.orelse, syntax, info);
            inject_run_calls(&mut statement.finalbody, syntax, info);
        }
        _ => {}
    }
}

fn call_stmt(name: &str, range: TextRange) -> ast::Stmt {
    let name_expr = ast::Expr::Name(ast::ExprName {
        range,
        id: ast::Identifier::new(name.to_string()),
        ctx: ast::ExprContext::Load,
    });
    let call = ast::Expr::Call(ast::ExprCall {
        range,
        func: Box::new(name_expr),
        args: Vec::new(),
        keywords: Vec::new(),
    });
    ast::Stmt::Expr(ast::StmtExpr {
        range,
        value: Box::new(call),
    })
}

fn rewrite_decorators(
    stmts: &mut [ast::Stmt],
    source: &str,
    filename: &str,
    registry: &Registry,
    aliases: &mut AliasGenerator,
    imports: &mut Vec<ast::Stmt>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for stmt in stmts {
        if let Some(decorators) = decorator_list(stmt) {
            for decorator in decorators {
                rewrite_decorator(
                    decorator,
                    source,
                    filename,
                    registry,
                    aliases,
                    imports,
                    diagnostics,
                );
            }
        }
        rewrite_nested_decorators(
            stmt,
            source,
            filename,
            registry,
            aliases,
            imports,
            diagnostics,
        );
    }
}

fn decorator_list(stmt: &mut ast::Stmt) -> Option<&mut Vec<ast::Expr>> {
    match stmt {
        ast::Stmt::FunctionDef(function) => Some(&mut function.decorator_list),
        ast::Stmt::AsyncFunctionDef(function) => Some(&mut function.decorator_list),
        ast::Stmt::ClassDef(class) => Some(&mut class.decorator_list),
        _ => None,
    }
}

fn rewrite_nested_decorators(
    stmt: &mut ast::Stmt,
    source: &str,
    filename: &str,
    registry: &Registry,
    aliases: &mut AliasGenerator,
    imports: &mut Vec<ast::Stmt>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match stmt {
        ast::Stmt::FunctionDef(function) => rewrite_decorators(
            &mut function.body,
            source,
            filename,
            registry,
            aliases,
            imports,
            diagnostics,
        ),
        ast::Stmt::AsyncFunctionDef(function) => rewrite_decorators(
            &mut function.body,
            source,
            filename,
            registry,
            aliases,
            imports,
            diagnostics,
        ),
        ast::Stmt::ClassDef(class) => rewrite_decorators(
            &mut class.body,
            source,
            filename,
            registry,
            aliases,
            imports,
            diagnostics,
        ),
        ast::Stmt::If(statement) => {
            rewrite_decorators(
                &mut statement.body,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            rewrite_decorators(
                &mut statement.orelse,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
        }
        ast::Stmt::For(statement) => {
            rewrite_decorators(
                &mut statement.body,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            rewrite_decorators(
                &mut statement.orelse,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
        }
        ast::Stmt::AsyncFor(statement) => {
            rewrite_decorators(
                &mut statement.body,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            rewrite_decorators(
                &mut statement.orelse,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
        }
        ast::Stmt::While(statement) => {
            rewrite_decorators(
                &mut statement.body,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            rewrite_decorators(
                &mut statement.orelse,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
        }
        ast::Stmt::With(statement) => rewrite_decorators(
            &mut statement.body,
            source,
            filename,
            registry,
            aliases,
            imports,
            diagnostics,
        ),
        ast::Stmt::AsyncWith(statement) => rewrite_decorators(
            &mut statement.body,
            source,
            filename,
            registry,
            aliases,
            imports,
            diagnostics,
        ),
        ast::Stmt::Match(statement) => {
            for case in &mut statement.cases {
                rewrite_decorators(
                    &mut case.body,
                    source,
                    filename,
                    registry,
                    aliases,
                    imports,
                    diagnostics,
                );
            }
        }
        ast::Stmt::Try(statement) => {
            rewrite_decorators(
                &mut statement.body,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            for handler in &mut statement.handlers {
                let ast::ExceptHandler::ExceptHandler(handler) = handler;
                rewrite_decorators(
                    &mut handler.body,
                    source,
                    filename,
                    registry,
                    aliases,
                    imports,
                    diagnostics,
                );
            }
            rewrite_decorators(
                &mut statement.orelse,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            rewrite_decorators(
                &mut statement.finalbody,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
        }
        ast::Stmt::TryStar(statement) => {
            rewrite_decorators(
                &mut statement.body,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            for handler in &mut statement.handlers {
                let ast::ExceptHandler::ExceptHandler(handler) = handler;
                rewrite_decorators(
                    &mut handler.body,
                    source,
                    filename,
                    registry,
                    aliases,
                    imports,
                    diagnostics,
                );
            }
            rewrite_decorators(
                &mut statement.orelse,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
            rewrite_decorators(
                &mut statement.finalbody,
                source,
                filename,
                registry,
                aliases,
                imports,
                diagnostics,
            );
        }
        _ => {}
    }
}

fn rewrite_decorator(
    decorator: &mut ast::Expr,
    source: &str,
    filename: &str,
    registry: &Registry,
    aliases: &mut AliasGenerator,
    imports: &mut Vec<ast::Stmt>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let (address, span, target) = match decorator {
        ast::Expr::Call(call) => match address_of(&call.func) {
            Some((address, span)) => (address, span, &mut *call.func),
            None => return,
        },
        other => match address_of(other) {
            Some((address, span)) => (address, span, other),
            None => return,
        },
    };
    match registry.resolve_decorator(&address) {
        Ok(composable) => {
            let alias = aliases.next("decorator");
            imports.push(alias_import(composable, &alias, span));
            *target = ast::Expr::Name(ast::ExprName {
                range: span,
                id: ast::Identifier::new(alias),
                ctx: ast::ExprContext::Load,
            });
        }
        Err(ResolveError::UnknownNamespace(_) | ResolveError::UnknownAddress(_))
            if address.split('.').next() == Some("decorators") =>
        {
            diagnostics.push(
                error(
                    source,
                    filename,
                    span,
                    format!("unknown decorator `{address}`"),
                )
                .with_help("declare it under `composables/decorators/`"),
            );
        }
        Err(ResolveError::Private(_)) => {
            diagnostics.push(
                error(
                    source,
                    filename,
                    span,
                    format!("decorator `{address}` is private to its file"),
                )
                .with_help("names starting with `_` are private; declare a public decorator"),
            );
        }
        Err(ResolveError::Ambiguous(_)) => {
            diagnostics.push(
                error(
                    source,
                    filename,
                    span,
                    format!("decorator address `{address}` is ambiguous"),
                )
                .with_help("rename one of the decorator functions or files"),
            );
        }
        Err(ResolveError::UnknownNamespace(_) | ResolveError::UnknownAddress(_)) => {}
    }
}

/// Rejects `import composables...` and relative imports that resolve into
/// `composables/` from inside that tree.
fn check_composable_imports(
    module: &ast::ModModule,
    source: &str,
    filename: &str,
    module_name: &str,
    package: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut collector = ImportCollector::default();
    for statement in &module.body {
        collector.visit_stmt(statement.clone());
    }
    for import in collector.imports {
        let Some(target) =
            resolve_import_module(module_name, package, import.level, import.module.as_deref())
        else {
            continue;
        };
        if target == "composables" || target.starts_with("composables.") {
            diagnostics.push(
                error(
                    source,
                    filename,
                    import.range,
                    "composables must not be imported explicitly",
                )
                .with_help("call a composable with `run address(...)`; no import is needed"),
            );
        }
    }
}

/// Derives the dotted module name and package of a project file.
fn module_identity(root: &Path, filename: &Path, is_composable_file: bool) -> (String, String) {
    let relative: Option<PathBuf> = match filename.strip_prefix(root) {
        Ok(relative) => Some(relative.to_path_buf()),
        Err(_) => fs::canonicalize(root)
            .ok()
            .zip(fs::canonicalize(filename).ok())
            .and_then(|(root, file)| file.strip_prefix(root).ok().map(Path::to_path_buf)),
    };
    let Some(relative) = relative else {
        if is_composable_file {
            let stem = filename
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            return (format!("composables.{stem}"), "composables".to_string());
        }
        return ("__main__".to_string(), String::new());
    };
    let mut parts: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let Some(last) = parts.last().cloned() else {
        return ("__main__".to_string(), String::new());
    };
    parts.pop();
    let stem = last.strip_suffix(".py").unwrap_or(&last);
    let is_package = stem == "__init__";
    if !is_package {
        parts.push(stem.to_string());
    }
    let name = parts.join(".");
    let package = if is_package {
        name.clone()
    } else {
        name.rsplit_once('.')
            .map(|(package, _)| package.to_string())
            .unwrap_or_default()
    };
    (name, package)
}

/// Resolves a module-level import target against the importer's module name.
fn resolve_import_module(
    module_name: &str,
    package: &str,
    level: usize,
    module: Option<&str>,
) -> Option<String> {
    if level == 0 {
        return module.map(str::to_string);
    }
    let base = if package.is_empty() {
        module_name
            .rsplit_once('.')
            .map(|(package, _)| package.to_string())
            .unwrap_or_default()
    } else {
        package.to_string()
    };
    let mut parts: Vec<&str> = base.split('.').filter(|part| !part.is_empty()).collect();
    for _ in 1..level {
        parts.pop();
    }
    let mut full = parts.join(".");
    if let Some(module) = module {
        if !full.is_empty() {
            full.push('.');
        }
        full.push_str(module);
    }
    (!full.is_empty()).then_some(full)
}

/// One `from ... import ...` statement, used by the cross-file file-local
/// check.
pub(crate) struct FromImport {
    pub module: Option<String>,
    pub level: usize,
    pub names: Vec<(String, TextRange)>,
}

/// Collects every `from ... import ...` statement (nested included).
pub(crate) fn from_imports(module: &rustpython_parser::ast::ModModule) -> Vec<FromImport> {
    let mut collector = FromImportCollector::default();
    for statement in &module.body {
        collector.visit_stmt(statement.clone());
    }
    collector.imports
}

#[derive(Default)]
struct FromImportCollector {
    imports: Vec<FromImport>,
}

impl ast::Visitor for FromImportCollector {
    fn visit_stmt_import_from(&mut self, node: ast::StmtImportFrom) {
        self.imports.push(FromImport {
            module: node.module.as_ref().map(ToString::to_string),
            level: node.level.map(|level| level.to_usize()).unwrap_or(0),
            names: node
                .names
                .iter()
                .map(|alias| (alias.name.to_string(), alias.range))
                .collect(),
        });
        self.generic_visit_stmt_import_from(node);
    }
}

#[derive(Default)]
struct ImportCollector {
    imports: Vec<ImportRecord>,
}

struct ImportRecord {
    module: Option<String>,
    level: usize,
    range: TextRange,
}

impl ast::Visitor for ImportCollector {
    fn visit_stmt_import(&mut self, node: ast::StmtImport) {
        for alias in &node.names {
            self.imports.push(ImportRecord {
                module: Some(alias.name.to_string()),
                level: 0,
                range: alias.range,
            });
        }
        self.generic_visit_stmt_import(node);
    }

    fn visit_stmt_import_from(&mut self, node: ast::StmtImportFrom) {
        self.imports.push(ImportRecord {
            module: node.module.as_ref().map(ToString::to_string),
            level: node.level.map(|level| level.to_usize()).unwrap_or(0),
            range: node.range,
        });
        self.generic_visit_stmt_import_from(node);
    }
}

struct Collector<'a> {
    offsets: &'a HashSet<usize>,
    run_exprs: Vec<(usize, ast::Expr)>,
}

impl<'a> Collector<'a> {
    fn new(offsets: &'a HashSet<usize>) -> Collector<'a> {
        Collector {
            offsets,
            run_exprs: Vec::new(),
        }
    }
}

impl ast::Visitor for Collector<'_> {
    fn visit_expr(&mut self, node: ast::Expr) {
        if let ast::Expr::Await(await_expr) = &node {
            let start = usize::from(await_expr.range.start());
            if self.offsets.contains(&start) {
                self.run_exprs.push((start, (*await_expr.value).clone()));
                // Keep descending: a run call may take another run call as an
                // argument (`run f(run g())`).
                self.generic_visit_expr(node);
                return;
            }
        }
        self.generic_visit_expr(node);
    }
}

/// Whether `path` is below `root/composables`.
pub fn is_composable_path(root: &Path, path: &Path) -> bool {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path.strip_prefix(root.join("composables")).is_ok()
}

/// Diagnostic helper for a run-local name used from another file.
pub fn file_local_error(source: &str, filename: &str, span: TextRange) -> Diagnostic {
    error(
        source,
        filename,
        span,
        "a `run name():` function is file-local and cannot be imported",
    )
    .with_help("write a composable in `composables/` instead")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_syntax::parse_hydro_module;

    fn project(files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hydro-composables-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        for (relative, source) in files {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, source).expect("write");
        }
        root
    }

    #[test]
    fn discovers_addresses_shorthand_private_and_decorators() {
        let root = project(&[
            (
                "composables/auth.py",
                "def login(name: str) -> str:\n    return name\n\ndef helper():\n    return 1\n\ndef _secret():\n    return 2\n",
            ),
            (
                "composables/network/reuse_tcp.py",
                "def reuse_tcp(host: str, port: int = 80):\n    return host\n\ndef connect():\n    return 1\n",
            ),
            (
                "composables/decorators/retry.py",
                "def retry(fn):\n    return fn\n",
            ),
        ]);
        let registry = Registry::discover(&root);
        assert!(registry.resolve("auth.login").is_ok());
        assert!(registry.resolve("auth.helper").is_ok());
        assert!(registry.resolve("network.reuse_tcp.connect").is_ok());
        assert!(registry.resolve("network.reuse_tcp").is_ok());
        assert_eq!(
            registry.resolve("auth._secret"),
            Err(ResolveError::Private("auth._secret".to_string()))
        );
        assert!(registry.resolve_decorator("decorators.retry").is_ok());
        assert_eq!(
            registry.resolve("nope.fn"),
            Err(ResolveError::UnknownNamespace("nope".to_string()))
        );
        assert_eq!(
            registry.resolve("auth.nope"),
            Err(ResolveError::UnknownAddress("auth.nope".to_string()))
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn run_local_functions_never_become_composable_addresses() {
        let root = project(&[(
            "composables/x.py",
            "run helper():\n    return 1\n\ndef public():\n    return 2\n",
        )]);
        let registry = Registry::discover(&root);
        assert!(registry.resolve("x.public").is_ok());
        assert_eq!(
            registry.resolve("x.helper"),
            Err(ResolveError::UnknownAddress("x.helper".to_string()))
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn parse_hydro_rewrites_run_with_original_span() {
        let source = "run auth.login(\"x\")\n";
        let (_module, _templates, syntax) =
            parse_hydro_module(source, "executors/main.py").expect("hydro parse");
        assert_eq!(syntax.expr_offsets.len(), 1);
        assert_eq!(syntax.def_offsets.len(), 0);
        let source = "run startup():\n    pass\n";
        let (_module, _templates, syntax) =
            parse_hydro_module(source, "executors/main.py").expect("hydro parse");
        assert!(syntax.def_offsets.contains(&0));
        let error = parse_hydro_module("run startup(x):\n    pass\n", "executors/main.py")
            .expect_err("run name takes no parameters");
        assert!(
            error
                .iter()
                .any(|diagnostic| diagnostic.message.contains("takes no parameters")),
            "{error:?}"
        );
        let error = parse_hydro_module("run = 3\n", "executors/main.py")
            .expect_err("run is a keyword in Hydro mode");
        assert!(
            error
                .iter()
                .any(|diagnostic| diagnostic.message.contains("`run` is a keyword")),
            "{error:?}"
        );
    }

    #[test]
    fn run_name_gets_a_call_after_the_definition() {
        let root = project(&[("composables/greeting.py", "def greeting():\n    return 1\n")]);
        let registry = Registry::discover(&root);
        let source = "run startup():\n    print('x')\n";
        let (mut module, _templates, syntax) =
            parse_hydro_module(source, "executors/main.py").expect("parse");
        let mut diagnostics = Vec::new();
        let info = prepare_module(
            &mut module,
            source,
            "executors/main.py",
            &syntax,
            &registry,
            TypeMode::None,
            false,
            &mut diagnostics,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(info.run_def_names, vec!["startup".to_string()]);
        assert_eq!(module.body.len(), 2, "def plus the inserted call");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bad_arguments_are_static_errors() {
        let root = project(&[(
            "composables/auth.py",
            "def login(name: str) -> str:\n    return name\n",
        )]);
        let registry = Registry::discover(&root);
        let source = "run auth.login(1)\n";
        let (mut module, _templates, syntax) =
            parse_hydro_module(source, "executors/main.py").expect("parse");
        let mut diagnostics = Vec::new();
        prepare_module(
            &mut module,
            source,
            "executors/main.py",
            &syntax,
            &registry,
            TypeMode::Strict,
            false,
            &mut diagnostics,
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("expects `str`")),
            "{diagnostics:?}"
        );
        let _ = fs::remove_dir_all(root);
    }
}
