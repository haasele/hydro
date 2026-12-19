//! Hydro project-layout checker (`docs/HYDRO_SEMANTICS.md`, HS1).
//!
//! The checker is active only for [`SemanticsMode::HydroNative`]. It scans the
//! five project root directories, validates placement (`def`/`class`), model
//! kinds, composable addresses and dependency direction, and builds the static
//! dependency graph written to `.hydro/graphs/`.
//!
//! Only files below the five roots are checked; `tests/`, `scripts/`, vendored
//! code and site-packages are exempt by construction.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rustpython_parser::ast;

use crate::diag::{line_col, Diagnostic};

/// Layer diagnostics. They share the `HYD04xx` block with `hydro.toml`
/// parsing (`HYD0401`).
pub mod layer_codes {
    /// `def`/`class` outside its only allowed directory.
    pub const PLACEMENT: &str = "HYD0402";
    /// Invalid or clashing composable address (including `-` in a file name).
    pub const COMPOSABLE: &str = "HYD0403";
    /// Model kind mismatch or duplicate model address across kinds.
    pub const MODEL: &str = "HYD0404";
    /// A dependency that points the wrong way.
    pub const LAYER: &str = "HYD0405";
    /// A dependency cycle.
    pub const CYCLE: &str = "HYD0406";
}

/// The five project root directories, in deterministic order.
pub const ROOTS: [&str; 5] = ["composables", "models", "executors", "connectors", "api"];

pub const MODEL_KINDS: [&str; 6] = [
    "classes",
    "dataclasses",
    "enums",
    "protocols",
    "typeddicts",
    "exceptions",
];

/// The role of a file, derived from its first path component below the project
/// root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Composables,
    Models,
    Executors,
    Connectors,
    Api,
}

impl Role {
    /// Maps the first path component below the project root to its role.
    pub fn from_component(component: &str) -> Option<Role> {
        Some(match component {
            "composables" => Role::Composables,
            "models" => Role::Models,
            "executors" => Role::Executors,
            "connectors" => Role::Connectors,
            "api" => Role::Api,
            _ => return None,
        })
    }

    /// Stable name used in graph files and diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Role::Composables => "composables",
            Role::Models => "models",
            Role::Executors => "executors",
            Role::Connectors => "connectors",
            Role::Api => "api",
        }
    }

    /// Whether a file of `self` may import a file of `target`.
    ///
    /// `models/` is usable from every layer and depends only on itself. The
    /// documented direction is `api -> connectors -> executors -> composables`
    /// with `connectors -> composables` and models available everywhere.
    pub fn allows(self, target: Role) -> bool {
        if target == Role::Models {
            return true;
        }
        match self {
            Role::Models => false,
            Role::Composables => target == Role::Composables,
            Role::Executors => target == Role::Composables,
            Role::Connectors => matches!(target, Role::Executors | Role::Composables),
            Role::Api => matches!(target, Role::Connectors),
        }
    }

    fn allowed_help(self) -> &'static str {
        match self {
            Role::Models => "`models/` may depend only on itself and the standard library",
            Role::Composables => "composables may depend on composables and models",
            Role::Executors => "executors may depend on composables and models only",
            Role::Connectors => "connectors may depend on executors, composables and models",
            Role::Api => "api may depend on connectors and models",
        }
    }
}

/// One node of the static dependency graph.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct GraphNode {
    /// Project-relative path with `/` separators.
    pub path: String,
    /// Layer role name.
    pub role: &'static str,
}

/// One resolved project-internal import.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct GraphEdge {
    /// Importer path.
    pub from: String,
    /// Imported path.
    pub to: String,
    /// 1-based line of the import statement.
    pub line: u32,
}

/// The deterministic static dependency graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DependencyGraph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

impl DependencyGraph {
    /// Serializes the graph as stable JSON (nodes and edges sorted).
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n  \"version\": 1,\n  \"nodes\": [\n");
        for (index, node) in self.nodes.iter().enumerate() {
            out.push_str(&format!(
                "    {{\"id\": \"{}\", \"role\": \"{}\"}}{}\n",
                json_escape(&node.path),
                json_escape(node.role),
                if index + 1 == self.nodes.len() {
                    ""
                } else {
                    ","
                }
            ));
        }
        out.push_str("  ],\n  \"edges\": [\n");
        for (index, edge) in self.edges.iter().enumerate() {
            out.push_str(&format!(
                "    {{\"from\": \"{}\", \"to\": \"{}\", \"line\": {}}}{}\n",
                json_escape(&edge.from),
                json_escape(&edge.to),
                edge.line,
                if index + 1 == self.edges.len() {
                    ""
                } else {
                    ","
                }
            ));
        }
        out.push_str("  ]\n}\n");
        out
    }

    /// Serializes the graph as a Mermaid `graph TD` document.
    pub fn to_mermaid(&self) -> String {
        let mut out = String::from("graph TD\n");
        let mut ids: HashMap<&str, String> = HashMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            let id = format!("n{index}");
            out.push_str(&format!(
                "  {id}[\"{}\"]:::{}\n",
                mermaid_escape(&node.path),
                node.role
            ));
            ids.insert(node.path.as_str(), id);
        }
        for edge in &self.edges {
            let (Some(from), Some(to)) = (ids.get(edge.from.as_str()), ids.get(edge.to.as_str()))
            else {
                continue;
            };
            out.push_str(&format!("  {from} --> {to}\n"));
        }
        for role in ["composables", "models", "executors", "connectors", "api"] {
            out.push_str(&format!("  classDef {role} fill:#eef,stroke:#446;\n"));
        }
        out
    }

    /// Writes `.hydro/graphs/dependencies.{json,mmd}` below `root`.
    pub fn write(&self, root: &Path) -> io::Result<()> {
        let directory = root.join(".hydro").join("graphs");
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("dependencies.json"), self.to_json())?;
        fs::write(directory.join("dependencies.mmd"), self.to_mermaid())?;
        Ok(())
    }
}

/// The result of checking a project: its graph and every violation.
#[derive(Clone, Debug, Default)]
pub struct CheckedProject {
    pub graph: DependencyGraph,
    pub diagnostics: Vec<Diagnostic>,
}

/// Checks the project rooted at `root`.
///
/// Files that fail to parse are skipped here: the compiler reports their
/// syntax diagnostics. The graph is always produced, including when violations
/// were found.
pub fn check_project(root: &Path) -> CheckedProject {
    let mut collector = Collector::default();
    let files = project_files(root);
    let mut parsed: Vec<FileInfo> = Vec::new();

    for rel in &files {
        let role = rel
            .split('/')
            .next()
            .and_then(Role::from_component)
            .expect("project_files returns only root files");
        let display = root.join(rel);
        let display_name = display.to_string_lossy().into_owned();
        let Ok(source) = fs::read_to_string(&display) else {
            continue;
        };
        // Parse ordinary Python first so `run` stays a legal identifier (a
        // project file may define `def run()`); only source that the ordinary
        // parser rejects is retried with the Hydro-native `run` grammar.
        let (module, run_def_offsets) =
            match rustpython_parser::parse_module_with_templates(&source, &display_name) {
                Ok(module_source) => {
                    let ast::Mod::Module(module) = module_source.module else {
                        continue;
                    };
                    (module, HashSet::new())
                }
                Err(_) => {
                    let Ok((module, _templates, syntax)) =
                        crate::run_syntax::parse_hydro_module(&source, &display_name)
                    else {
                        continue;
                    };
                    (module, syntax.def_offsets)
                }
            };
        let mut info = FileInfo {
            rel: rel.clone(),
            display: display_name,
            role,
            source,
            functions: Vec::new(),
            classes: Vec::new(),
            imports: Vec::new(),
            run_def_offsets,
        };
        walk_stmts(
            &module.body,
            &mut info,
            &mut WalkContext::default(),
            &mut collector.diagnostics,
        );
        parsed.push(info);
    }

    collector.check_composables(&parsed, root);
    collector.check_models(&parsed);
    let module_index = module_index(&parsed);
    let edges = resolve_edges(&parsed, &module_index, &mut collector.diagnostics);
    collector.check_cycles(&parsed, &edges);

    let nodes = parsed
        .iter()
        .map(|file| GraphNode {
            path: file.rel.clone(),
            role: file.role.name(),
        })
        .collect();
    let mut graph = DependencyGraph {
        nodes,
        edges: edges
            .iter()
            .map(|edge| GraphEdge {
                from: parsed[edge.from].rel.clone(),
                to: parsed[edge.to].rel.clone(),
                line: edge.line,
            })
            .collect(),
    };
    graph.nodes.sort();
    graph.edges.sort();
    graph.edges.dedup();

    collector
        .diagnostics
        .sort_by_key(|diagnostic| (diagnostic.file.clone(), diagnostic.line, diagnostic.col));
    collector.diagnostics.dedup();

    // The graph is a product of the check, not only of a successful compile:
    // write it for a violating project too. The caller still receives the
    // graph for in-memory use, and a read-only tree is not a source error.
    let _ = graph.write(root);

    CheckedProject {
        graph,
        diagnostics: collector.diagnostics,
    }
}

#[derive(Default)]
struct Collector {
    diagnostics: Vec<Diagnostic>,
}

impl Collector {
    fn check_composables(&mut self, files: &[FileInfo], root: &Path) {
        let mut addresses: BTreeMap<String, (String, u32, u32)> = BTreeMap::new();

        for file in files {
            if file.role != Role::Composables {
                continue;
            }
            let relative = &file.rel["composables/".len()..];
            let namespace = namespace_from(relative, is_init_file(relative));
            if namespace.is_empty() {
                continue;
            }
            if namespace.split('.').any(|part| part.contains('-')) {
                self.diagnostics.push(
                    Diagnostic::new(
                        &file.display,
                        1,
                        1,
                        format!("composable namespace `{namespace}` contains `-`"),
                    )
                    .with_code(layer_codes::COMPOSABLE)
                    .with_help("rename the file or directory to use `_` instead of `-`"),
                );
                continue;
            }
            for function in &file.functions {
                let last = namespace.rsplit('.').next().unwrap_or("");
                let mut register = |address: String, line: u32, col: u32, end_col: u32| {
                    if let Some((other, other_line, other_col)) = addresses.get(&address) {
                        self.diagnostics.push(
                            Diagnostic::new(
                                &file.display,
                                line,
                                col,
                                format!(
                                    "composable address `{address}` clashes with `{other}:{other_line}:{other_col}`"
                                ),
                            )
                            .with_code(layer_codes::COMPOSABLE)
                            .with_span(end_col)
                            .with_help(
                                "rename one of the functions or files; ambiguous addresses are never resolved randomly",
                            ),
                        );
                        return;
                    }
                    addresses.insert(address, (file.rel.clone(), line, col));
                };
                register(
                    format!("{namespace}.{}", function.name),
                    function.line,
                    function.col,
                    function.end_col,
                );
                if function.name == last {
                    register(
                        namespace.clone(),
                        function.line,
                        function.col,
                        function.end_col,
                    );
                }
            }
        }

        // A file and a same-named directory produce the same namespace.
        for file in files {
            if file.role != Role::Composables {
                continue;
            }
            let relative = &file.rel["composables/".len()..];
            if is_init_file(relative) {
                continue;
            }
            let file_namespace = namespace_from(relative, false);
            let directory = root
                .join("composables")
                .join(file_namespace.replace('.', "/"));
            if directory.is_dir() {
                self.diagnostics.push(
                    Diagnostic::new(
                        &file.display,
                        1,
                        1,
                        format!(
                            "composable namespace `{file_namespace}` is both a file and a directory"
                        ),
                    )
                    .with_code(layer_codes::COMPOSABLE)
                    .with_help("rename the file or directory so the address is unambiguous"),
                );
            }
        }

        // A composable file with several public functions is valid; only the
        // same public name twice in one file is ambiguous.
        for file in files {
            if file.role != Role::Composables {
                continue;
            }
            let mut seen: HashSet<&str> = HashSet::new();
            for function in &file.functions {
                if !seen.insert(function.name.as_str()) {
                    self.diagnostics.push(
                        Diagnostic::new(
                            &file.display,
                            function.line,
                            function.col,
                            format!(
                                "duplicate public composable function `{}` in one file",
                                function.name
                            ),
                        )
                        .with_code(layer_codes::COMPOSABLE)
                        .with_span(function.end_col)
                        .with_help("keep one definition per public function name"),
                    );
                }
            }
        }
    }

    fn check_models(&mut self, files: &[FileInfo]) {
        let mut addresses: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for file in files {
            if file.role != Role::Models {
                continue;
            }
            let parts: Vec<&str> = file.rel.split('/').collect();
            if parts.len() < 3 {
                self.diagnostics.push(
                    Diagnostic::new(
                        &file.display,
                        1,
                        1,
                        "model file must live in `models/<kind>/`",
                    )
                    .with_code(layer_codes::MODEL)
                    .with_help("use classes/, dataclasses/, enums/, protocols/, typeddicts/ or exceptions/"),
                );
                continue;
            }
            let kind = parts[1];
            if !MODEL_KINDS.contains(&kind) {
                self.diagnostics.push(
                    Diagnostic::new(
                        &file.display,
                        1,
                        1,
                        format!("unknown model kind directory `{kind}`"),
                    )
                    .with_code(layer_codes::MODEL)
                    .with_help("known kinds are classes/, dataclasses/, enums/, protocols/, typeddicts/ and exceptions/"),
                );
                continue;
            }
            let address = model_address(&file.rel);
            addresses
                .entry(address.clone())
                .or_default()
                .push((file.rel.clone(), kind.to_string()));

            for class in &file.classes {
                if class.kind != kind {
                    self.diagnostics.push(
                        Diagnostic::new(
                            &file.display,
                            class.line,
                            class.col,
                            format!(
                                "`{}` is a {} but lives in `models/{kind}/`",
                                class.name, class.kind
                            ),
                        )
                        .with_code(layer_codes::MODEL)
                        .with_span(class.end_col)
                        .with_help(format!("move it to `models/{}/`", class.kind)),
                    );
                }
            }
        }

        for (address, locations) in addresses {
            if locations.len() > 1 {
                let (first, _) = &locations[0];
                for (path, kind) in locations.iter().skip(1) {
                    self.diagnostics.push(
                        Diagnostic::new(
                            path,
                            1,
                            1,
                            format!(
                                "model address `{address}` is defined in more than one kind (`{kind}` and `{}`)",
                                locations[0].1
                            ),
                        )
                        .with_code(layer_codes::MODEL)
                        .with_help(format!(
                            "keep one kind per model address; the first definition is `{first}`"
                        )),
                    );
                }
            }
        }
    }

    fn check_cycles(&mut self, files: &[FileInfo], edges: &[ResolvedEdge]) {
        let count = files.len();
        let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); count];
        let mut lines: HashMap<(usize, usize), (u32, u32)> = HashMap::new();
        for edge in edges {
            if !adjacency[edge.from].contains(&edge.to) {
                adjacency[edge.from].push(edge.to);
            }
            lines
                .entry((edge.from, edge.to))
                .and_modify(|current| {
                    if (edge.line, edge.col) < *current {
                        *current = (edge.line, edge.col);
                    }
                })
                .or_insert((edge.line, edge.col));
        }
        for neighbours in &mut adjacency {
            neighbours.sort_unstable();
            neighbours.dedup();
        }

        let components = strong_components(&adjacency);
        for component in components {
            let members: HashSet<usize> = component.iter().copied().collect();
            let has_cycle = component.len() > 1
                || component
                    .first()
                    .is_some_and(|node| adjacency[*node].contains(node));
            if !has_cycle {
                continue;
            }
            let Some(cycle) = find_cycle(&component, &adjacency, &members) else {
                continue;
            };
            let mut best: Option<((usize, usize), (u32, u32))> = None;
            for pair in cycle.windows(2) {
                let key = (pair[0], pair[1]);
                if let Some(location) = lines.get(&key) {
                    if best.is_none_or(|(_, current)| *location < current) {
                        best = Some((key, *location));
                    }
                }
            }
            let Some(((from, _), (line, col))) = best else {
                continue;
            };
            let mut names: Vec<&str> = cycle.iter().map(|node| files[*node].rel.as_str()).collect();
            names.push(files[from].rel.as_str());
            self.diagnostics.push(
                Diagnostic::new(
                    &files[from].display,
                    line,
                    col,
                    format!("dependency cycle: {}", names.join(" -> ")),
                )
                .with_code(layer_codes::CYCLE)
                .with_help("break the cycle; imports must follow api -> connectors -> executors -> composables"),
            );
        }
    }
}

#[derive(Default)]
struct WalkContext {
    in_class: bool,
    in_function: bool,
}

struct FileInfo {
    rel: String,
    display: String,
    role: Role,
    #[allow(dead_code)]
    source: String,
    functions: Vec<PublicFunction>,
    classes: Vec<ModelClass>,
    imports: Vec<ImportRecord>,
    /// `run name():` definitions are part of their construct and never count
    /// as ordinary `def`s for placement.
    run_def_offsets: HashSet<usize>,
}

struct PublicFunction {
    name: String,
    line: u32,
    col: u32,
    end_col: u32,
}

struct ModelClass {
    name: String,
    kind: &'static str,
    line: u32,
    col: u32,
    end_col: u32,
}

struct ImportRecord {
    module: String,
    names: Vec<String>,
    level: usize,
    line: u32,
    col: u32,
}

fn walk_stmts(
    statements: &[ast::Stmt],
    file: &mut FileInfo,
    context: &mut WalkContext,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for statement in statements {
        match statement {
            ast::Stmt::FunctionDef(function) => {
                let offset = u32::from(function.range.start()) as usize;
                if !file.run_def_offsets.contains(&offset) {
                    check_function(
                        &function.name,
                        function.range,
                        &function.body,
                        function.decorator_list.as_slice(),
                        file,
                        context,
                        diagnostics,
                    );
                }
                let mut nested = WalkContext {
                    in_class: context.in_class,
                    in_function: true,
                };
                walk_stmts(&function.body, file, &mut nested, diagnostics);
            }
            ast::Stmt::AsyncFunctionDef(function) => {
                let offset = u32::from(function.range.start()) as usize;
                if !file.run_def_offsets.contains(&offset) {
                    check_function(
                        &function.name,
                        function.range,
                        &function.body,
                        function.decorator_list.as_slice(),
                        file,
                        context,
                        diagnostics,
                    );
                }
                let mut nested = WalkContext {
                    in_class: context.in_class,
                    in_function: true,
                };
                walk_stmts(&function.body, file, &mut nested, diagnostics);
            }
            ast::Stmt::ClassDef(class) => {
                check_class(class, file, context, diagnostics);
                let mut nested = WalkContext {
                    in_class: true,
                    in_function: context.in_function,
                };
                walk_stmts(&class.body, file, &mut nested, diagnostics);
            }
            ast::Stmt::Import(import) => {
                for alias in &import.names {
                    file.imports.push(ImportRecord {
                        module: alias.name.to_string(),
                        names: Vec::new(),
                        level: 0,
                        line: line_col(&file.source, u32::from(alias.range.start()) as usize).0,
                        col: line_col(&file.source, u32::from(alias.range.start()) as usize).1,
                    });
                }
            }
            ast::Stmt::ImportFrom(import) => {
                let (line, col) = line_col(&file.source, u32::from(import.range.start()) as usize);
                file.imports.push(ImportRecord {
                    module: import
                        .module
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                    names: import
                        .names
                        .iter()
                        .map(|alias| alias.name.to_string())
                        .collect(),
                    level: import.level.map(|level| level.to_usize()).unwrap_or(0),
                    line,
                    col,
                });
            }
            ast::Stmt::If(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
                walk_stmts(&statement.orelse, file, context, diagnostics);
            }
            ast::Stmt::For(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
                walk_stmts(&statement.orelse, file, context, diagnostics);
            }
            ast::Stmt::AsyncFor(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
                walk_stmts(&statement.orelse, file, context, diagnostics);
            }
            ast::Stmt::While(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
                walk_stmts(&statement.orelse, file, context, diagnostics);
            }
            ast::Stmt::With(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
            }
            ast::Stmt::AsyncWith(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
            }
            ast::Stmt::Match(statement) => {
                for case in &statement.cases {
                    walk_stmts(&case.body, file, context, diagnostics);
                }
            }
            ast::Stmt::Try(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    walk_stmts(&handler.body, file, context, diagnostics);
                }
                walk_stmts(&statement.orelse, file, context, diagnostics);
                walk_stmts(&statement.finalbody, file, context, diagnostics);
            }
            ast::Stmt::TryStar(statement) => {
                walk_stmts(&statement.body, file, context, diagnostics);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    walk_stmts(&handler.body, file, context, diagnostics);
                }
                walk_stmts(&statement.orelse, file, context, diagnostics);
                walk_stmts(&statement.finalbody, file, context, diagnostics);
            }
            _ => {}
        }
    }
}

fn check_function(
    name: &ast::Identifier,
    range: rustpython_parser::text_size::TextRange,
    _body: &[ast::Stmt],
    _decorators: &[ast::Expr],
    file: &mut FileInfo,
    context: &WalkContext,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let offset = u32::from(range.start()) as usize;
    let (line, col) = line_col(&file.source, offset);
    let (_, end_col) = line_col(&file.source, u32::from(range.end()) as usize);
    if context.in_class {
        if file.role != Role::Models {
            diagnostics.push(
                Diagnostic::new(
                    &file.display,
                    line,
                    col,
                    format!("method `{name}` is only allowed inside `models/`"),
                )
                .with_code(layer_codes::PLACEMENT)
                .with_span(end_col)
                .with_help("move the class to `models/<kind>/`; executors, connectors and api hold no classes"),
            );
        }
        return;
    }
    if context.in_function {
        if file.role != Role::Composables {
            diagnostics.push(
                Diagnostic::new(
                    &file.display,
                    line,
                    col,
                    format!("nested function `{name}` is only allowed in `composables/`"),
                )
                .with_code(layer_codes::PLACEMENT)
                .with_span(end_col)
                .with_help("move the helper to `composables/`"),
            );
        }
        return;
    }
    match file.role {
        Role::Composables => {
            if !name.starts_with('_') {
                file.functions.push(PublicFunction {
                    name: name.to_string(),
                    line,
                    col,
                    end_col,
                });
            }
        }
        _ => diagnostics.push(
            Diagnostic::new(
                &file.display,
                line,
                col,
                format!("`def {name}` is only allowed in `composables/`"),
            )
            .with_code(layer_codes::PLACEMENT)
            .with_span(end_col)
            .with_help(format!(
                "move `{name}` to `composables/`; {} holds no free functions",
                file.role.name()
            )),
        ),
    }
}

fn check_class(
    class: &ast::StmtClassDef,
    file: &mut FileInfo,
    context: &WalkContext,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let offset = u32::from(class.range.start()) as usize;
    let (line, col) = line_col(&file.source, offset);
    let (_, end_col) = line_col(&file.source, u32::from(class.range.end()) as usize);
    if file.role != Role::Models {
        diagnostics.push(
            Diagnostic::new(
                &file.display,
                line,
                col,
                format!("`class {}` is only allowed in `models/`", class.name),
            )
            .with_code(layer_codes::PLACEMENT)
            .with_span(end_col)
            .with_help("move the class to `models/<kind>/`; composables, executors, connectors and api hold no classes"),
        );
        return;
    }
    if context.in_function {
        diagnostics.push(
            Diagnostic::new(
                &file.display,
                line,
                col,
                format!(
                    "`class {}` must not be defined inside a function",
                    class.name
                ),
            )
            .with_code(layer_codes::PLACEMENT)
            .with_span(end_col)
            .with_help("move the class to a module under `models/<kind>/`"),
        );
        return;
    }
    file.classes.push(ModelClass {
        name: class.name.to_string(),
        kind: model_kind(class),
        line,
        col,
        end_col,
    });
}

fn model_kind(class: &ast::StmtClassDef) -> &'static str {
    if class
        .decorator_list
        .iter()
        .any(|decorator| last_name(decorator) == Some("dataclass"))
    {
        return "dataclasses";
    }
    let bases: Vec<&str> = class.bases.iter().filter_map(last_name).collect();
    if bases
        .iter()
        .any(|base| matches!(*base, "TypedDict" | "NamedTuple"))
    {
        return "typeddicts";
    }
    if bases.contains(&"Protocol") {
        return "protocols";
    }
    if bases.iter().any(|base| {
        matches!(
            *base,
            "Enum" | "IntEnum" | "StrEnum" | "Flag" | "IntFlag" | "ReprEnum" | "EnumType"
        ) || base.ends_with("Enum")
            || base.ends_with("Flag")
    }) {
        return "enums";
    }
    if bases.iter().any(|base| {
        matches!(*base, "BaseException" | "Exception" | "BaseExceptionGroup")
            || base.ends_with("Error")
            || base.ends_with("Exception")
    }) {
        return "exceptions";
    }
    "classes"
}

fn last_name(expression: &ast::Expr) -> Option<&str> {
    match expression {
        ast::Expr::Name(name) => Some(name.id.as_str()),
        ast::Expr::Attribute(attribute) => Some(attribute.attr.as_str()),
        // `@dataclass(frozen=True)` and `@enum.unique(...)` keep their name on
        // the call target.
        ast::Expr::Call(call) => last_name(&call.func),
        _ => None,
    }
}

/// All `.py` files below the five roots, as `/`-separated relative paths.
pub(crate) fn project_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for role in ROOTS {
        let directory = root.join(role);
        if !directory.is_dir() {
            continue;
        }
        collect_python_files(&directory, root, &mut files);
    }
    files.sort();
    files.dedup();
    files
}

fn collect_python_files(directory: &Path, root: &Path, files: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name == "__pycache__" || name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_python_files(&path, root, files);
        } else if crate::source_ext::is_source_path(&path) {
            if let Ok(relative) = path.strip_prefix(root) {
                let parts: Vec<String> = relative
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy().into_owned())
                    .collect();
                files.push(parts.join("/"));
            }
        }
    }
}

fn is_init_file(relative: &str) -> bool {
    relative
        .rsplit('/')
        .next()
        .is_some_and(crate::source_ext::is_init_name)
}

fn namespace_from(relative: &str, is_init: bool) -> String {
    let without_extension = relative
        .strip_suffix(".hy")
        .or_else(|| relative.strip_suffix(".py"))
        .unwrap_or(relative)
        .replace('/', ".");
    if is_init {
        without_extension
            .strip_suffix(".__init__")
            .or_else(|| without_extension.strip_suffix("__init__"))
            .unwrap_or(&without_extension)
            .trim_end_matches('.')
            .to_string()
    } else {
        without_extension
    }
}

fn model_address(relative: &str) -> String {
    let parts: Vec<&str> = relative.split('/').collect();
    if parts.len() < 3 {
        return relative.replace('/', ".");
    }
    let mut address = String::from("models");
    for part in parts.iter().skip(2) {
        let part = crate::source_ext::strip_source_suffix(part).unwrap_or(part);
        if part == "__init__" {
            continue;
        }
        address.push('.');
        address.push_str(part);
    }
    address
}

fn module_index(files: &[FileInfo]) -> HashMap<String, usize> {
    let mut index = HashMap::new();
    for (position, file) in files.iter().enumerate() {
        let module = file
            .rel
            .strip_suffix(".hy")
            .or_else(|| file.rel.strip_suffix(".py"))
            .unwrap_or(&file.rel)
            .replace('/', ".");
        let module = module
            .strip_suffix(".__init__")
            .unwrap_or(&module)
            .to_string();
        index.insert(module, position);
    }
    index
}

#[derive(Clone, Copy, Debug)]
struct ResolvedEdge {
    from: usize,
    to: usize,
    line: u32,
    col: u32,
}

fn resolve_edges(
    files: &[FileInfo],
    index: &HashMap<String, usize>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<ResolvedEdge> {
    let mut edges = Vec::new();
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    for (from, file) in files.iter().enumerate() {
        let package = package_of(&file.rel);
        for import in &file.imports {
            let base = resolve_module_name(&package, import);
            let mut candidates = Vec::new();
            candidates.push(base.clone());
            for name in &import.names {
                if name != "*" {
                    candidates.push(format!("{base}.{name}"));
                }
            }
            for candidate in candidates {
                let Some(&to) = index.get(&candidate) else {
                    continue;
                };
                if to == from {
                    continue;
                }
                if !seen.insert((from, to)) {
                    continue;
                }
                let target = files[to].role;
                if !file.role.allows(target) {
                    diagnostics.push(
                        Diagnostic::new(
                            &file.display,
                            import.line,
                            import.col,
                            format!(
                                "`{}` may not depend on `{}` (`{}`)",
                                file.role.name(),
                                target.name(),
                                files[to].rel
                            ),
                        )
                        .with_code(layer_codes::LAYER)
                        .with_help(file.role.allowed_help()),
                    );
                }
                edges.push(ResolvedEdge {
                    from,
                    to,
                    line: import.line,
                    col: import.col,
                });
            }
        }
    }
    edges
}

fn package_of(relative: &str) -> String {
    let module = relative
        .strip_suffix(".hy")
        .or_else(|| relative.strip_suffix(".py"))
        .unwrap_or(relative)
        .replace('/', ".");
    if module.ends_with(".__init__") {
        module
            .strip_suffix(".__init__")
            .unwrap_or(&module)
            .to_string()
    } else {
        module
            .rsplit_once('.')
            .map(|(package, _)| package.to_string())
            .unwrap_or_default()
    }
}

fn resolve_module_name(package: &str, import: &ImportRecord) -> String {
    if import.level == 0 {
        return import.module.clone();
    }
    let mut parts: Vec<&str> = package.split('.').filter(|part| !part.is_empty()).collect();
    let pop = import.level.saturating_sub(1);
    for _ in 0..pop {
        parts.pop();
    }
    let mut module = parts.join(".");
    if !import.module.is_empty() {
        if !module.is_empty() {
            module.push('.');
        }
        module.push_str(&import.module);
    }
    module
}

fn strong_components(adjacency: &[Vec<usize>]) -> Vec<Vec<usize>> {
    struct Tarjan<'a> {
        adjacency: &'a [Vec<usize>],
        index: usize,
        indices: Vec<Option<usize>>,
        low: Vec<usize>,
        stack: Vec<usize>,
        on_stack: Vec<bool>,
        components: Vec<Vec<usize>>,
    }
    impl Tarjan<'_> {
        fn visit(&mut self, node: usize) {
            self.indices[node] = Some(self.index);
            self.low[node] = self.index;
            self.index += 1;
            self.stack.push(node);
            self.on_stack[node] = true;
            for &next in &self.adjacency[node] {
                match self.indices[next] {
                    None => {
                        self.visit(next);
                        self.low[node] = self.low[node].min(self.low[next]);
                    }
                    Some(index) if self.on_stack[next] => {
                        self.low[node] = self.low[node].min(index);
                    }
                    _ => {}
                }
            }
            if self.low[node] == self.indices[node].unwrap_or(usize::MAX) {
                let mut component = Vec::new();
                while let Some(member) = self.stack.pop() {
                    self.on_stack[member] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                component.sort_unstable();
                self.components.push(component);
            }
        }
    }
    let count = adjacency.len();
    let mut tarjan = Tarjan {
        adjacency,
        index: 0,
        indices: vec![None; count],
        low: vec![0; count],
        stack: Vec::new(),
        on_stack: vec![false; count],
        components: Vec::new(),
    };
    for node in 0..count {
        if tarjan.indices[node].is_none() {
            tarjan.visit(node);
        }
    }
    tarjan.components
}

fn find_cycle(
    component: &[usize],
    adjacency: &[Vec<usize>],
    members: &HashSet<usize>,
) -> Option<Vec<usize>> {
    let start = *component.first()?;
    let mut stack = vec![start];
    let mut visited = HashSet::new();
    if search_cycle(start, start, adjacency, members, &mut visited, &mut stack) {
        return Some(stack);
    }
    None
}

fn search_cycle(
    current: usize,
    start: usize,
    adjacency: &[Vec<usize>],
    members: &HashSet<usize>,
    visited: &mut HashSet<usize>,
    stack: &mut Vec<usize>,
) -> bool {
    for &next in &adjacency[current] {
        if !members.contains(&next) {
            continue;
        }
        if next == start {
            return true;
        }
        if !visited.insert(next) {
            continue;
        }
        stack.push(next);
        if search_cycle(next, start, adjacency, members, visited, stack) {
            return true;
        }
        stack.pop();
    }
    false
}

pub(crate) fn json_escape(value: &str) -> String {
    let mut out = String::new();
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character => out.push(character),
        }
    }
    out
}

fn mermaid_escape(value: &str) -> String {
    value.replace('"', "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "hydro-layers-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create project");
        path
    }

    fn write(root: &Path, relative: &str, source: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(path, source).expect("write source");
    }

    #[test]
    fn def_outside_composables_is_an_error() {
        let root = temp_project("def-placement");
        for role in ["executors", "connectors", "api"] {
            write(
                &root,
                &format!("{role}/module.py"),
                "def helper():\n    return 1\n",
            );
        }
        write(
            &root,
            "composables/helper.py",
            "def helper():\n    return 1\n",
        );
        let checked = check_project(&root);
        assert_eq!(
            checked
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == layer_codes::PLACEMENT)
                .count(),
            3,
            "{:?}",
            checked.diagnostics
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn class_outside_models_is_an_error() {
        let root = temp_project("class-placement");
        write(&root, "composables/thing.py", "class Thing:\n    pass\n");
        write(
            &root,
            "models/classes/thing.py",
            "class Thing:\n    def method(self):\n        return 1\n",
        );
        let checked = check_project(&root);
        let placement: Vec<&Diagnostic> = checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == layer_codes::PLACEMENT)
            .collect();
        assert_eq!(placement.len(), 1, "{:?}", checked.diagnostics);
        assert!(placement[0].message.contains("class Thing"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn wrong_model_kind_is_an_error() {
        let root = temp_project("model-kind");
        write(
            &root,
            "models/classes/user.py",
            "from dataclasses import dataclass\n\n@dataclass\nclass User:\n    name: str\n",
        );
        write(
            &root,
            "models/dataclasses/person.py",
            "from dataclasses import dataclass\n\n@dataclass\nclass Person:\n    name: str\n",
        );
        let checked = check_project(&root);
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layer_codes::MODEL
                    && diagnostic.file.ends_with("models/classes/user.py")),
            "{:?}",
            checked.diagnostics
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn duplicate_model_address_across_kinds_is_an_error() {
        let root = temp_project("model-duplicate");
        write(&root, "models/classes/user.py", "class User:\n    pass\n");
        write(
            &root,
            "models/dataclasses/user.py",
            "from dataclasses import dataclass\n\n@dataclass\nclass User:\n    name: str\n",
        );
        let checked = check_project(&root);
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layer_codes::MODEL
                    && diagnostic.message.contains("model address `models.user`")),
            "{:?}",
            checked.diagnostics
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn composable_addresses_clash_and_hyphens_are_errors() {
        let root = temp_project("composable-address");
        write(&root, "composables/auth.py", "def login():\n    return 1\n");
        write(
            &root,
            "composables/auth/__init__.py",
            "def logout():\n    return 2\n",
        );
        write(
            &root,
            "composables/my-file.py",
            "def run():\n    return 3\n",
        );
        let checked = check_project(&root);
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layer_codes::COMPOSABLE
                    && diagnostic.message.contains("both a file and a directory")),
            "{:?}",
            checked.diagnostics
        );
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layer_codes::COMPOSABLE
                    && diagnostic.message.contains("contains `-`")
                    && diagnostic
                        .help
                        .as_deref()
                        .is_some_and(|help| help.contains("`_`"))),
            "{:?}",
            checked.diagnostics
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn several_public_functions_in_one_file_are_allowed() {
        let root = temp_project("several-functions");
        write(
            &root,
            "composables/math.py",
            "def add(a: int, b: int) -> int:\n    return a + b\n\ndef sub(a: int, b: int) -> int:\n    return a - b\n",
        );
        let checked = check_project(&root);
        assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn layer_violations_and_cycles_are_reported() {
        let root = temp_project("layers");
        write(
            &root,
            "composables/a.py",
            "from executors import main\n\ndef a():\n    return 1\n",
        );
        write(
            &root,
            "executors/main.py",
            "from composables.a import a\n\nprint(a())\n",
        );
        write(
            &root,
            "api/http.py",
            "from api import other\n\ndef api():\n    return 1\n",
        );
        write(&root, "connectors/run.py", "import api.http\n");
        let checked = check_project(&root);
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layer_codes::LAYER
                    && diagnostic.message.contains("composables")
                    && diagnostic.message.contains("executors")),
            "{:?}",
            checked.diagnostics
        );
        assert!(
            checked.diagnostics.iter().any(|diagnostic| {
                diagnostic.code == layer_codes::LAYER
                    && diagnostic.message.contains("connectors")
                    && diagnostic.message.contains("api")
            }),
            "{:?}",
            checked.diagnostics
        );
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == layer_codes::CYCLE),
            "a two-file import cycle must be reported: {:?}",
            checked.diagnostics
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn graph_output_is_deterministic_and_marks_violations() {
        let root = temp_project("graph");
        write(
            &root,
            "composables/greeting.py",
            "def greeting():\n    return 'hi'\n",
        );
        write(
            &root,
            "executors/main.py",
            "from composables.greeting import greeting\n\nprint(greeting())\n",
        );
        let first = check_project(&root);
        let second = check_project(&root);
        assert_eq!(first.graph.to_json(), second.graph.to_json());
        assert_eq!(first.graph.to_mermaid(), second.graph.to_mermaid());
        assert!(first.graph.to_json().contains("composables/greeting.py"));
        assert!(first.graph.to_json().contains("executors/main.py"));
        first.graph.write(&root).expect("write graph");
        let written =
            fs::read_to_string(root.join(".hydro/graphs/dependencies.json")).expect("read graph");
        assert_eq!(written, first.graph.to_json());
        let _ = fs::remove_dir_all(root);
    }
}
