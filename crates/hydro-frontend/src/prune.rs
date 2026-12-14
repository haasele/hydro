//! Graph-based dead-code pruning for Hydro Semantics (HS5).
//!
//! Pruning runs only for [`hydro_ir::SemanticsMode::HydroNative`] with
//! `[build] prune = true` (the default) and [`crate::CompileOptions::prune`] not
//! disabled. It computes the functions reachable from the application entry and
//! the loaded module bodies, removes unreachable functions from the typed IR
//! (the IR contract is unchanged: only entries are removed and ids remapped),
//! and writes a deterministic `.hydro/graphs/pruned.json` report.
//!
//! The analysis is deliberately conservative: computed-name dynamic access
//! keeps the module it occurs in, decorators/dunders/`__all__` are roots, and
//! address/name/string occurrences that can name a composable count as uses.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use hydro_ir::{
    Callee, CompClause, CompTarget, DeleteTarget, Expr, ExprKind, Function, FunctionId, Handler,
    Program, Stmt, StmtKind, UnpackTarget,
};
use rustpython_parser::ast::{self, Visitor};

use crate::composables::Registry;
use crate::LoadedModule;

/// One function entry in the pruning report.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PrunedFunction {
    pub name: String,
    pub file: String,
    pub reason: String,
}

/// Deterministic `pruned.json` document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrunedReport {
    pub version: u32,
    pub kept: Vec<PrunedFunction>,
    pub removed: Vec<PrunedFunction>,
}

impl PrunedReport {
    pub const VERSION: u32 = 1;

    pub fn new(kept: Vec<PrunedFunction>, removed: Vec<PrunedFunction>) -> PrunedReport {
        let mut report = PrunedReport {
            version: Self::VERSION,
            kept,
            removed,
        };
        report.sort();
        report
    }

    fn sort(&mut self) {
        self.kept.sort();
        self.removed.sort();
    }

    /// Serializes the report as stable JSON (sorted arrays, one object per
    /// line).
    pub fn to_json(&self) -> String {
        let mut out = format!("{{\n  \"version\": {},\n  \"kept\": [\n", self.version);
        for (index, entry) in self.kept.iter().enumerate() {
            out.push_str(&format!(
                "    {{\"name\": \"{}\", \"file\": \"{}\", \"reason\": \"{}\"}}{}\n",
                json_escape(&entry.name),
                json_escape(&entry.file),
                json_escape(&entry.reason),
                if index + 1 == self.kept.len() {
                    ""
                } else {
                    ","
                }
            ));
        }
        out.push_str("  ],\n  \"removed\": [\n");
        for (index, entry) in self.removed.iter().enumerate() {
            out.push_str(&format!(
                "    {{\"name\": \"{}\", \"file\": \"{}\", \"reason\": \"{}\"}}{}\n",
                json_escape(&entry.name),
                json_escape(&entry.file),
                json_escape(&entry.reason),
                if index + 1 == self.removed.len() {
                    ""
                } else {
                    ","
                }
            ));
        }
        out.push_str("  ]\n}\n");
        out
    }

    /// Writes `.hydro/graphs/pruned.json` below `root`.
    pub fn write(&self, root: &Path) -> io::Result<()> {
        let directory = root.join(".hydro").join("graphs");
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("pruned.json"), self.to_json())
    }

    /// Reads a report written by [`PrunedReport::write`].
    pub fn read(path: &Path) -> io::Result<PrunedReport> {
        let source = fs::read_to_string(path)?;
        parse_report(&source).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not a valid pruned report", path.display()),
            )
        })
    }
}

/// Reads a `pruned.json` report (alias for [`PrunedReport::read`]).
pub fn read(path: &Path) -> io::Result<PrunedReport> {
    PrunedReport::read(path)
}

/// Project context for one pruning run.
pub(crate) struct PruneRequest<'a> {
    pub root: &'a Path,
    pub registry: &'a Registry,
}

#[derive(Clone)]
struct FunctionMeta {
    name: String,
    file: String,
    unit: usize,
    is_module_body: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct ComposableKey {
    module: String,
    function: String,
}

enum Use<'a> {
    Function(FunctionId),
    Global(&'a str, &'a str),
    ModuleAttr(&'a str, &'a str),
}

struct MirrorSkip<'a> {
    module_key: &'a str,
    top_level: &'a HashMap<String, FunctionId>,
}

/// Computes reachability, prunes unreachable functions from `program`, writes
/// `.hydro/graphs/pruned.json`, and returns the remapped program.
pub(crate) fn prune_program(
    program: Program,
    units: &[LoadedModule],
    unit_ranges: &[(usize, usize)],
    unit_top_level: &[HashMap<String, FunctionId>],
    unit_module_keys: &[String],
    entry_index: usize,
    request: PruneRequest<'_>,
) -> Program {
    let function_count = program.functions.len();
    let meta = build_meta(
        &program,
        units,
        unit_ranges,
        unit_top_level,
        entry_index,
        request.root,
    );

    // Global-table function bindings: `(module key, global name) -> function`.
    let mut global_targets: HashMap<(String, String), Vec<FunctionId>> = HashMap::new();
    for (unit_index, top_level) in unit_top_level.iter().enumerate() {
        let module_key = &unit_module_keys[unit_index];
        for (name, id) in top_level {
            push_unique(
                global_targets
                    .entry((module_key.clone(), name.clone()))
                    .or_default(),
                *id,
            );
        }
    }
    for function in &program.functions {
        collect_global_bindings(&function.body, &mut global_targets);
    }

    // Project composable keys for name/attribute/string address scanning.
    let loaded_unit_names: HashSet<String> = units.iter().map(|unit| unit.name.clone()).collect();
    let mut composable_keys: HashMap<String, Vec<ComposableKey>> = HashMap::new();
    let mut composable_module_keys: HashMap<String, Vec<ComposableKey>> = HashMap::new();
    let mut registry_functions: BTreeSet<(String, String)> = BTreeSet::new();
    let mut composable_targets: HashMap<ComposableKey, FunctionId> = HashMap::new();
    let loaded_by_name: HashMap<&str, usize> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| (unit.name.as_str(), index))
        .collect();
    for composable in request.registry.all() {
        let key = ComposableKey {
            module: composable.module.clone(),
            function: composable.function.clone(),
        };
        registry_functions.insert((composable.module.clone(), composable.function.clone()));
        add_key(&mut composable_keys, &composable.address, &key);
        add_key(
            &mut composable_keys,
            &format!("{}.{}", composable.module, composable.function),
            &key,
        );
        add_key(&mut composable_keys, &composable.function, &key);
        if let Some(namespace) = composable.module.strip_prefix("composables.") {
            add_key(&mut composable_module_keys, namespace, &key);
        }
        add_key(&mut composable_module_keys, &composable.module, &key);
        if let Some(&unit_index) = loaded_by_name.get(composable.module.as_str()) {
            if let Some(&id) = unit_top_level[unit_index].get(&composable.function) {
                composable_targets.insert(key, id);
            }
        }
    }

    // Per-unit dynamic analysis and address references.
    let is_project_unit: Vec<bool> = units
        .iter()
        .map(|unit| {
            let root =
                fs::canonicalize(request.root).unwrap_or_else(|_| request.root.to_path_buf());
            let display = Path::new(&unit.display);
            let display = fs::canonicalize(display).unwrap_or_else(|_| display.to_path_buf());
            display.starts_with(&root)
        })
        .collect();
    let mut dynamic_self: Vec<bool> = vec![false; units.len()];
    let mut dynamic_targets: Vec<HashSet<String>> = vec![HashSet::new(); units.len()];
    let mut import_any: Vec<bool> = vec![false; units.len()];
    let mut project_all_dynamic: Vec<bool> = vec![false; units.len()];
    let mut referenced: HashSet<ComposableKey> = HashSet::new();
    let mut unit_extra_roots: Vec<(FunctionId, &'static str)> = Vec::new();
    let mut unit_keep_classes: Vec<HashSet<String>> = vec![HashSet::new(); units.len()];
    let mut all_base_class_names: HashSet<String> = HashSet::new();
    for (unit_index, unit) in units.iter().enumerate() {
        let mut analysis = DynamicVisitor::new(
            unit,
            &loaded_unit_names,
            is_project_unit[unit_index],
            &mut dynamic_targets[unit_index],
        );
        for statement in &unit.module.body {
            analysis.visit_stmt(statement.clone());
        }
        dynamic_self[unit_index] = analysis.dynamic_self;
        import_any[unit_index] = analysis.import_any;
        project_all_dynamic[unit_index] = analysis.project_all_dynamic;

        let mut references = ReferenceVisitor {
            keys: &composable_keys,
            module_keys: &composable_module_keys,
            found: &mut referenced,
        };
        for statement in &unit.module.body {
            references.visit_stmt(statement.clone());
        }

        // Decorated definitions, dunders, entry hooks and `__all__` entries
        // stay in every module.
        let mut styled = ModuleConstructs::default();
        collect_module_constructs(&unit.module.body, &mut styled);
        for (name, id) in &unit_top_level[unit_index] {
            if styled.decorated.contains(name) {
                unit_extra_roots.push((*id, "decorator"));
            }
            if is_dunder_function(name) || name == "load_tests" {
                unit_extra_roots.push((*id, "dunder"));
            }
            if styled.all_names.contains(name) {
                unit_extra_roots.push((*id, "__all__"));
            }
            if unit.name.starts_with("composables.decorators") {
                unit_extra_roots.push((*id, "decorator"));
            }
        }
        for class_name in &styled.keep_all_classes {
            unit_keep_classes[unit_index].insert(class_name.clone());
        }
        for class_name in styled.class_names {
            if styled.all_names.contains(&class_name) {
                unit_keep_classes[unit_index].insert(class_name);
            }
        }
        all_base_class_names.extend(styled.base_class_names);
    }

    // Map module-level classes to their methods, and remember which function
    // ids are methods of which class. A class that is instantiated/referenced
    // keeps every method (conservative); an unreachable class keeps only its
    // dunder methods and any method reached some other way.
    let mut class_methods: HashMap<(String, String), Vec<FunctionId>> = HashMap::new();
    let mut method_to_class: HashMap<FunctionId, (String, String)> = HashMap::new();
    for (unit_index, &(start, end)) in unit_ranges.iter().enumerate() {
        let _ = end;
        let module_key = &unit_module_keys[unit_index];
        let module_body = &program.functions[start];
        let mut defs = Vec::new();
        collect_ir_class_defs(&module_body.body, &mut defs);
        for (class_name, methods) in defs {
            let key = (module_key.clone(), class_name.clone());
            for (method_name, method_id) in methods {
                push_unique(class_methods.entry(key.clone()).or_default(), method_id);
                method_to_class.insert(method_id, key.clone());
                if is_dunder_function(&method_name)
                    || method_name == "__init_subclass__"
                    || method_name == "__set_name__"
                {
                    unit_extra_roots.push((method_id, "dunder"));
                }
            }
        }
    }
    let mut keep_all_class_keys: HashSet<(String, String)> = HashSet::new();
    for (unit_index, names) in unit_keep_classes.iter().enumerate() {
        for name in names {
            keep_all_class_keys.insert((unit_module_keys[unit_index].clone(), name.clone()));
        }
    }
    for key in class_methods.keys() {
        if all_base_class_names.contains(&key.1) {
            keep_all_class_keys.insert(key.clone());
        }
    }

    // Registry composables may also be addressed from project files outside the
    // entry's import graph (`api/` route tables, for example). An occurrence
    // anywhere in the checked project counts as a use until HS6 records
    // explicit reference edges.
    scan_project_references(
        request.root,
        &composable_keys,
        &composable_module_keys,
        &mut referenced,
    );

    // A module that uses computed-name dynamic access keeps every function in
    // itself; a `getattr` on a known module alias also keeps that target
    // module. `__import__`/`importlib` additionally keep direct dependencies.
    let mut dynamic_units: HashSet<usize> = HashSet::new();
    let any_project_all = project_all_dynamic.iter().any(|flag| *flag);
    for (unit_index, is_dynamic) in dynamic_self.iter().enumerate() {
        if *is_dynamic {
            dynamic_units.insert(unit_index);
        }
        if any_project_all && is_project_unit[unit_index] {
            dynamic_units.insert(unit_index);
        }
        for target in &dynamic_targets[unit_index] {
            if let Some(target_index) = match_loaded_unit(target, units) {
                dynamic_units.insert(target_index);
            }
        }
        if import_any[unit_index] {
            dynamic_units.insert(unit_index);
            if is_project_unit[unit_index] {
                for (index, is_project) in is_project_unit.iter().enumerate() {
                    if *is_project {
                        dynamic_units.insert(index);
                    }
                }
            } else {
                for &dep in &units[unit_index].deps {
                    dynamic_units.insert(dep);
                }
            }
        }
    }

    // Seed roots and run a fixed-point reachability walk over the typed IR.
    let mut kept: Vec<bool> = vec![false; function_count];
    let mut reasons: Vec<Option<String>> = vec![None; function_count];
    let mut queue: Vec<FunctionId> = Vec::new();
    let enqueue = |id: FunctionId,
                   reason: &str,
                   kept: &mut Vec<bool>,
                   reasons: &mut Vec<Option<String>>,
                   queue: &mut Vec<FunctionId>| {
        let index = id as usize;
        if index >= kept.len() || kept[index] {
            return;
        }
        kept[index] = true;
        reasons[index] = Some(reason.to_string());
        queue.push(id);
    };

    enqueue(program.main, "entry", &mut kept, &mut reasons, &mut queue);
    for &initializer in &program.initializers {
        if initializer != program.main {
            enqueue(
                initializer,
                "module initializer",
                &mut kept,
                &mut reasons,
                &mut queue,
            );
        }
    }
    for (id, reason) in &unit_extra_roots {
        enqueue(*id, reason, &mut kept, &mut reasons, &mut queue);
    }
    for key in &referenced {
        if let Some(&id) = composable_targets.get(key) {
            enqueue(id, "address reference", &mut kept, &mut reasons, &mut queue);
        }
    }
    for &unit_index in &dynamic_units {
        let (start, end) = unit_ranges[unit_index];
        for id in start..end {
            enqueue(
                id as FunctionId,
                "dynamic access keeps module",
                &mut kept,
                &mut reasons,
                &mut queue,
            );
        }
    }
    let mut reachable_classes: HashSet<(String, String)> = HashSet::new();
    for key in &keep_all_class_keys {
        if reachable_classes.insert(key.clone()) {
            if let Some(methods) = class_methods.get(key) {
                for &method in methods {
                    enqueue(method, "reachable", &mut kept, &mut reasons, &mut queue);
                }
            }
        }
    }

    let mut cursor = 0usize;
    while cursor < queue.len() {
        let id = queue[cursor];
        cursor += 1;
        let function = &program.functions[id as usize];
        let unit_info = meta.get(id as usize).map(|entry| entry.unit);
        let is_module_body = meta[id as usize].is_module_body;
        let mirror = unit_info
            .filter(|_unit| is_module_body)
            .map(|unit| MirrorSkip {
                module_key: &unit_module_keys[unit],
                top_level: &unit_top_level[unit],
            });
        let mut uses: Vec<usize> = Vec::new();
        let mut globals: Vec<(String, String)> = Vec::new();
        for param in &function.params {
            if let Some(default_expr) = &param.default_expr {
                walk_expr(default_expr, &mut |use_ref| match use_ref {
                    Use::Function(target) => uses.push(target as usize),
                    Use::Global(module, name) | Use::ModuleAttr(module, name) => {
                        globals.push((module.to_string(), name.to_string()));
                    }
                });
            }
        }
        walk_body(
            &function.body,
            mirror.as_ref(),
            is_module_body,
            &mut |use_ref| match use_ref {
                Use::Function(target) => uses.push(target as usize),
                Use::Global(module, name) | Use::ModuleAttr(module, name) => {
                    globals.push((module.to_string(), name.to_string()));
                }
            },
        );
        for (module, name) in globals {
            if let Some(targets) = global_targets.get(&(module.clone(), name.clone())) {
                for &target in targets {
                    uses.push(target as usize);
                }
            }
            let class_key = (module, name);
            if class_methods.contains_key(&class_key) && reachable_classes.insert(class_key.clone())
            {
                if let Some(methods) = class_methods.get(&class_key) {
                    for &method in methods {
                        uses.push(method as usize);
                    }
                }
            }
        }
        for target in uses {
            if target < function_count {
                if kept[target] && reasons[target].as_deref() == Some("address reference") {
                    reasons[target] = Some("reachable".to_string());
                }
                enqueue(
                    target as FunctionId,
                    "reachable",
                    &mut kept,
                    &mut reasons,
                    &mut queue,
                );
                if let Some(class_key) = method_to_class.get(&(target as FunctionId)) {
                    if reachable_classes.insert(class_key.clone()) {
                        if let Some(methods) = class_methods.get(class_key) {
                            for &method in methods {
                                enqueue(method, "reachable", &mut kept, &mut reasons, &mut queue);
                            }
                        }
                    }
                }
            }
        }
    }

    // Build the report before remapping so names and files are the original
    // ones.
    let mut kept_entries = Vec::new();
    let mut removed_entries = Vec::new();
    for (index, function_meta) in meta.iter().enumerate() {
        let reason = if kept[index] {
            if dynamic_units.contains(&function_meta.unit) {
                "dynamic access keeps module".to_string()
            } else {
                reasons[index]
                    .clone()
                    .unwrap_or_else(|| "reachable".to_string())
            }
        } else {
            "unreachable".to_string()
        };
        let entry = PrunedFunction {
            name: function_meta.name.clone(),
            file: function_meta.file.clone(),
            reason,
        };
        if kept[index] {
            kept_entries.push(entry);
        } else {
            removed_entries.push(entry);
        }
    }
    // Registry composables that were never loaded at all are still auditable
    // as removed, or as a kept address reference.
    let mut loaded_registry_functions: HashSet<(String, String)> = HashSet::new();
    for (unit_index, top_level) in unit_top_level.iter().enumerate() {
        let unit_name = &units[unit_index].name;
        if !unit_name.starts_with("composables.") {
            continue;
        }
        for name in top_level.keys() {
            loaded_registry_functions.insert((unit_name.clone(), name.clone()));
        }
    }
    for (module, function) in &registry_functions {
        if loaded_registry_functions.contains(&(module.clone(), function.clone())) {
            continue;
        }
        let file = request
            .registry
            .all()
            .find(|entry| entry.module == *module && entry.function == *function)
            .map(|entry| relative_file(request.root, &entry.file.to_string_lossy()))
            .unwrap_or_default();
        let key = ComposableKey {
            module: module.clone(),
            function: function.clone(),
        };
        let entry = PrunedFunction {
            name: format!("{module}.{function}"),
            file,
            reason: if referenced.contains(&key) {
                "address reference".to_string()
            } else {
                "unreachable".to_string()
            },
        };
        if referenced.contains(&key) {
            kept_entries.push(entry);
        } else {
            removed_entries.push(entry);
        }
    }

    let report = PrunedReport::new(kept_entries, removed_entries);
    let _ = report.write(request.root);

    // Remove unreachable entries and remap every remaining FunctionId.
    let mut old_to_new: Vec<Option<FunctionId>> = vec![None; function_count];
    let mut new_functions: Vec<Function> = Vec::with_capacity(function_count);
    for (index, mut function) in program.functions.into_iter().enumerate() {
        if !kept[index] {
            continue;
        }
        if meta[index].is_module_body {
            let unit = meta[index].unit;
            let module_key = &unit_module_keys[unit];
            let skip = MirrorSkip {
                module_key,
                top_level: &unit_top_level[unit],
            };
            function
                .body
                .retain(|stmt| !mirror_statement_removed(stmt, &skip, &kept));
            filter_module_class_methods(&mut function.body, module_key, &reachable_classes, &kept);
        }
        let new_id = new_functions.len() as FunctionId;
        old_to_new[index] = Some(new_id);
        new_functions.push(function);
    }
    for function in &mut new_functions {
        remap_function(function, &old_to_new);
    }
    let remap_root = |id: FunctionId| -> FunctionId {
        old_to_new
            .get(id as usize)
            .and_then(|mapped| *mapped)
            .unwrap_or(id)
    };
    Program {
        source_name: program.source_name,
        functions: new_functions,
        main: remap_root(program.main),
        initializers: program.initializers.into_iter().map(remap_root).collect(),
    }
}

fn build_meta(
    program: &Program,
    units: &[LoadedModule],
    unit_ranges: &[(usize, usize)],
    _unit_top_level: &[HashMap<String, FunctionId>],
    _entry_index: usize,
    root: &Path,
) -> Vec<FunctionMeta> {
    let mut meta = vec![
        FunctionMeta {
            name: String::new(),
            file: String::new(),
            unit: 0,
            is_module_body: false,
        };
        program.functions.len()
    ];
    for (unit_index, &(start, end)) in unit_ranges.iter().enumerate() {
        let file = relative_file(root, &units[unit_index].display);
        for id in start..end.min(program.functions.len()) {
            meta[id] = FunctionMeta {
                name: program.functions[id].name.clone(),
                file: file.clone(),
                unit: unit_index,
                is_module_body: id == start,
            };
        }
    }
    meta
}

fn relative_file(root: &Path, display: &str) -> String {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let path = Path::new(display);
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match path.strip_prefix(&root) {
        Ok(relative) => relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => display.to_string(),
    }
}

fn add_key(keys: &mut HashMap<String, Vec<ComposableKey>>, key: &str, target: &ComposableKey) {
    if key.is_empty() {
        return;
    }
    let entries = keys.entry(key.to_string()).or_default();
    if !entries.contains(target) {
        entries.push(target.clone());
    }
}

fn push_unique<T: PartialEq>(values: &mut Vec<T>, value: T) {
    if !values.contains(&value) {
        values.push(value);
    }
}

fn match_loaded_unit(target: &str, units: &[LoadedModule]) -> Option<usize> {
    if let Some(index) = units.iter().position(|unit| unit.name == target) {
        return Some(index);
    }
    units
        .iter()
        .enumerate()
        .filter(|(_, unit)| {
            !unit.name.is_empty()
                && (target.starts_with(&format!("{}.", unit.name))
                    || unit.name.starts_with(&format!("{target}.")))
        })
        .max_by_key(|(_, unit)| unit.name.len())
        .map(|(index, _)| index)
}

fn is_dunder_function(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

fn collect_global_bindings(
    body: &[Stmt],
    global_targets: &mut HashMap<(String, String), Vec<FunctionId>>,
) {
    fn walk_stmts(body: &[Stmt], global_targets: &mut HashMap<(String, String), Vec<FunctionId>>) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::GlobalSet {
                    module,
                    name,
                    value,
                } => {
                    if let ExprKind::FunctionRef(id) = &value.kind {
                        push_unique(
                            global_targets
                                .entry((module.clone(), name.clone()))
                                .or_default(),
                            *id,
                        );
                    }
                }
                StmtKind::If {
                    then_body,
                    else_body,
                    ..
                }
                | StmtKind::While {
                    body: then_body,
                    else_body,
                    ..
                }
                | StmtKind::ForRange {
                    body: then_body,
                    else_body,
                    ..
                }
                | StmtKind::ForEach {
                    body: then_body,
                    else_body,
                    ..
                } => {
                    walk_stmts(then_body, global_targets);
                    walk_stmts(else_body, global_targets);
                }
                StmtKind::Try {
                    body,
                    handlers,
                    else_body,
                    finally_body,
                }
                | StmtKind::TryStar {
                    body,
                    handlers,
                    else_body,
                    finally_body,
                } => {
                    walk_stmts(body, global_targets);
                    for handler in handlers {
                        walk_stmts(&handler.body, global_targets);
                    }
                    walk_stmts(else_body, global_targets);
                    walk_stmts(finally_body, global_targets);
                }
                _ => {}
            }
        }
    }
    walk_stmts(body, global_targets);
}

#[derive(Default)]
struct ModuleConstructs {
    decorated: HashSet<String>,
    all_names: HashSet<String>,
    class_names: HashSet<String>,
    keep_all_classes: HashSet<String>,
    base_class_names: HashSet<String>,
}

fn collect_module_constructs(body: &[ast::Stmt], out: &mut ModuleConstructs) {
    for statement in body {
        match statement {
            ast::Stmt::FunctionDef(function) => {
                let name = function.name.to_string();
                if !function.decorator_list.is_empty() {
                    out.decorated.insert(name);
                }
            }
            ast::Stmt::AsyncFunctionDef(function) => {
                let name = function.name.to_string();
                if !function.decorator_list.is_empty() {
                    out.decorated.insert(name);
                }
            }
            ast::Stmt::ClassDef(class) => {
                let class_name = class.name.to_string();
                out.class_names.insert(class_name.clone());
                if !class.decorator_list.is_empty() {
                    out.keep_all_classes.insert(class_name.clone());
                }
                for base in &class.bases {
                    if let Some(name) = base_name(base) {
                        out.base_class_names.insert(name);
                    }
                }
                for member in &class.body {
                    match member {
                        ast::Stmt::FunctionDef(function) if !function.decorator_list.is_empty() => {
                            out.keep_all_classes.insert(class_name.clone());
                        }
                        ast::Stmt::AsyncFunctionDef(function)
                            if !function.decorator_list.is_empty() =>
                        {
                            out.keep_all_classes.insert(class_name.clone());
                        }
                        _ => {}
                    }
                }
            }
            ast::Stmt::Assign(assign) => {
                if assign
                    .targets
                    .iter()
                    .any(|target| matches!(target, ast::Expr::Name(name) if name.id.as_str() == "__all__"))
                {
                    collect_string_names(&assign.value, &mut out.all_names);
                }
            }
            ast::Stmt::AugAssign(assign) => {
                if matches!(&*assign.target, ast::Expr::Name(name) if name.id.as_str() == "__all__")
                {
                    collect_string_names(&assign.value, &mut out.all_names);
                }
            }
            ast::Stmt::If(statement) => {
                collect_module_constructs(&statement.body, out);
                collect_module_constructs(&statement.orelse, out);
            }
            ast::Stmt::For(statement) => {
                collect_module_constructs(&statement.body, out);
                collect_module_constructs(&statement.orelse, out);
            }
            ast::Stmt::AsyncFor(statement) => {
                collect_module_constructs(&statement.body, out);
                collect_module_constructs(&statement.orelse, out);
            }
            ast::Stmt::While(statement) => {
                collect_module_constructs(&statement.body, out);
                collect_module_constructs(&statement.orelse, out);
            }
            ast::Stmt::With(statement) => collect_module_constructs(&statement.body, out),
            ast::Stmt::AsyncWith(statement) => collect_module_constructs(&statement.body, out),
            ast::Stmt::Match(statement) => {
                for case in &statement.cases {
                    collect_module_constructs(&case.body, out);
                }
            }
            ast::Stmt::Try(statement) => {
                collect_module_constructs(&statement.body, out);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_module_constructs(&handler.body, out);
                }
                collect_module_constructs(&statement.orelse, out);
                collect_module_constructs(&statement.finalbody, out);
            }
            ast::Stmt::TryStar(statement) => {
                collect_module_constructs(&statement.body, out);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_module_constructs(&handler.body, out);
                }
                collect_module_constructs(&statement.orelse, out);
                collect_module_constructs(&statement.finalbody, out);
            }
            _ => {}
        }
    }
}

fn scan_project_references(
    root: &Path,
    keys: &HashMap<String, Vec<ComposableKey>>,
    module_keys: &HashMap<String, Vec<ComposableKey>>,
    found: &mut HashSet<ComposableKey>,
) {
    for relative in crate::layers::project_files(root) {
        let path = root.join(&relative);
        let Ok(source) = fs::read_to_string(&path) else {
            continue;
        };
        let display = path.to_string_lossy().into_owned();
        let parsed = rustpython_parser::parse_module_with_templates(&source, &display)
            .ok()
            .and_then(|parsed| match parsed.module {
                ast::Mod::Module(module) => Some(module),
                _ => None,
            })
            .or_else(|| {
                crate::run_syntax::parse_hydro_module(&source, &display)
                    .ok()
                    .map(|(module, _, _)| module)
            });
        let Some(module) = parsed else {
            continue;
        };
        let mut visitor = ReferenceVisitor {
            keys,
            module_keys,
            found,
        };
        for statement in &module.body {
            visitor.visit_stmt(statement.clone());
        }
    }
}

fn base_name(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::Name(name) => Some(name.id.to_string()),
        ast::Expr::Attribute(attribute) => Some(attribute.attr.to_string()),
        ast::Expr::Subscript(subscript) => base_name(&subscript.value),
        _ => None,
    }
}

fn collect_ir_class_defs(body: &[Stmt], out: &mut Vec<(String, Vec<(String, FunctionId)>)>) {
    fn walk(body: &[Stmt], out: &mut Vec<(String, Vec<(String, FunctionId)>)>) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::ClassDef { name, methods, .. } => {
                    out.push((
                        name.clone(),
                        methods
                            .iter()
                            .map(|method| (method.name.clone(), method.function))
                            .collect(),
                    ));
                }
                StmtKind::If {
                    then_body,
                    else_body,
                    ..
                }
                | StmtKind::While {
                    body: then_body,
                    else_body,
                    ..
                }
                | StmtKind::ForRange {
                    body: then_body,
                    else_body,
                    ..
                }
                | StmtKind::ForEach {
                    body: then_body,
                    else_body,
                    ..
                } => {
                    walk(then_body, out);
                    walk(else_body, out);
                }
                StmtKind::Try {
                    body,
                    handlers,
                    else_body,
                    finally_body,
                }
                | StmtKind::TryStar {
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
    walk(body, out);
}

fn collect_string_names(expr: &ast::Expr, names: &mut HashSet<String>) {
    match expr {
        ast::Expr::Constant(constant) => {
            if let ast::Constant::Str(value) = &constant.value {
                names.insert(value.clone());
            }
        }
        ast::Expr::List(list) => {
            for element in &list.elts {
                collect_string_names(element, names);
            }
        }
        ast::Expr::Tuple(tuple) => {
            for element in &tuple.elts {
                collect_string_names(element, names);
            }
        }
        ast::Expr::Set(set) => {
            for element in &set.elts {
                collect_string_names(element, names);
            }
        }
        ast::Expr::BinOp(binop) => {
            collect_string_names(&binop.left, names);
            collect_string_names(&binop.right, names);
        }
        _ => {}
    }
}

/// AST visitor that detects computed-name dynamic access and records which
/// module names it can reach.
struct DynamicVisitor<'a> {
    aliases: HashMap<String, String>,
    loaded_names: &'a HashSet<String>,
    base_package: String,
    module_name: String,
    is_project: bool,
    dynamic_self: bool,
    dynamic_targets: &'a mut HashSet<String>,
    import_any: bool,
    project_all_dynamic: bool,
}

impl<'a> DynamicVisitor<'a> {
    fn new(
        unit: &LoadedModule,
        loaded_names: &'a HashSet<String>,
        is_project: bool,
        dynamic_targets: &'a mut HashSet<String>,
    ) -> DynamicVisitor<'a> {
        let base_package = if unit.name == "__main__" {
            unit.package.clone()
        } else if unit.name == unit.package {
            unit.name.clone()
        } else {
            unit.name
                .rsplit_once('.')
                .map(|(package, _)| package.to_string())
                .unwrap_or_else(|| unit.package.clone())
        };
        DynamicVisitor {
            aliases: HashMap::new(),
            loaded_names,
            base_package,
            module_name: unit.name.clone(),
            is_project,
            dynamic_self: false,
            dynamic_targets,
            import_any: false,
            project_all_dynamic: false,
        }
    }

    fn resolve_module(&self, module: &str, level: usize) -> String {
        if level == 0 {
            return module.to_string();
        }
        let mut parts: Vec<&str> = self
            .base_package
            .split('.')
            .filter(|part| !part.is_empty())
            .collect();
        for _ in 1..level {
            parts.pop();
        }
        let mut full = parts.join(".");
        if !module.is_empty() {
            if !full.is_empty() {
                full.push('.');
            }
            full.push_str(module);
        }
        if full.is_empty() {
            self.module_name.clone()
        } else {
            full
        }
    }

    fn record_import(&mut self, node: &ast::StmtImport) {
        for alias in &node.names {
            let module = alias.name.to_string();
            if module == "importlib" || module.starts_with("importlib.") {
                self.dynamic_self = true;
            }
            if is_importlib_module(&module) {
                self.dynamic_self = true;
            }
            let bound = alias
                .asname
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| module.split('.').next().unwrap_or("").to_string());
            let target = if alias.asname.is_some() {
                module.clone()
            } else {
                module.split('.').next().unwrap_or("").to_string()
            };
            self.aliases.insert(bound, target);
        }
    }

    fn record_from_import(&mut self, node: &ast::StmtImportFrom) {
        let level = node.level.map(|level| level.to_usize()).unwrap_or(0);
        let module = self.resolve_module(
            node.module
                .as_ref()
                .map(ToString::to_string)
                .as_deref()
                .unwrap_or(""),
            level,
        );
        if is_importlib_module(&module) {
            self.dynamic_self = true;
        }
        for alias in &node.names {
            let name = alias.name.to_string();
            if name == "*" {
                continue;
            }
            let bound = alias
                .asname
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| name.clone());
            let full = format!("{module}.{name}");
            let target = if self.loaded_names.contains(&full) {
                full
            } else {
                module.clone()
            };
            self.aliases.insert(bound, target);
        }
    }

    fn receiver_module(&self, expr: &ast::Expr) -> Option<String> {
        let path = dotted_expr(expr)?;
        if self.loaded_names.contains(&path) {
            return Some(path);
        }
        let (first, rest) = match path.split_once('.') {
            Some((first, rest)) => (first, Some(rest)),
            None => (path.as_str(), None),
        };
        let base = self.aliases.get(first)?.clone();
        let resolved = match rest {
            Some(rest) => format!("{base}.{rest}"),
            None => base,
        };
        Some(resolved)
    }

    fn inspect_call(&mut self, call: &ast::ExprCall) {
        let Some(name) = callable_name(&call.func) else {
            return;
        };
        let simple = name.rsplit('.').next().unwrap_or(&name);
        match simple {
            "getattr" | "hasattr" | "setattr" | "delattr" => {
                let literal_name = call.args.get(1).is_some_and(|argument| {
                    matches!(
                        argument,
                        ast::Expr::Constant(constant)
                            if matches!(constant.value, ast::Constant::Str(_))
                    )
                });
                let receiver = call.args.first();
                let target = receiver.and_then(|receiver| self.receiver_module(receiver));
                if let Some(target) = target {
                    self.dynamic_targets.insert(target);
                } else if !literal_name || matches!(simple, "setattr" | "delattr") {
                    // A computed name on an object can reach attributes or
                    // methods, never unreferenced module-level functions. In a
                    // project module the receiver may still be a module passed
                    // as a parameter, so keep the project modules as a sound
                    // bound; stdlib helpers such as `setattr(self, name, v)`
                    // stay narrow.
                    if self.is_project {
                        self.dynamic_self = true;
                        self.project_all_dynamic = true;
                    }
                }
            }
            "globals" | "locals" => {
                self.dynamic_self = true;
            }
            "vars" => {
                if call.args.is_empty() {
                    self.dynamic_self = true;
                } else if let Some(receiver) = call.args.first() {
                    if let Some(target) = self.receiver_module(receiver) {
                        self.dynamic_targets.insert(target);
                    } else if self.is_project {
                        self.dynamic_self = true;
                        self.project_all_dynamic = true;
                    }
                }
            }
            "eval" | "exec" => {
                self.dynamic_self = true;
            }
            "__import__" => {
                self.dynamic_self = true;
                let literal = call.args.first().and_then(|argument| match argument {
                    ast::Expr::Constant(constant) => match &constant.value {
                        ast::Constant::Str(value) => Some(value.clone()),
                        _ => None,
                    },
                    _ => None,
                });
                match literal {
                    Some(module) => {
                        if self.loaded_names.contains(&module) {
                            self.dynamic_targets.insert(module);
                        }
                    }
                    None => {
                        self.import_any = true;
                        if self.is_project {
                            self.project_all_dynamic = true;
                        }
                    }
                }
            }
            _ if name.starts_with("importlib.") => {
                self.dynamic_self = true;
                if name.ends_with("import_module") {
                    let literal = call.args.first().and_then(|argument| match argument {
                        ast::Expr::Constant(constant) => match &constant.value {
                            ast::Constant::Str(value) => Some(value.clone()),
                            _ => None,
                        },
                        _ => None,
                    });
                    match literal {
                        Some(module) => {
                            if self.loaded_names.contains(&module) {
                                self.dynamic_targets.insert(module);
                            }
                        }
                        None => {
                            self.import_any = true;
                            if self.is_project {
                                self.project_all_dynamic = true;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_importlib_module(module: &str) -> bool {
    module == "importlib" || module.starts_with("importlib.")
}

impl Visitor for DynamicVisitor<'_> {
    fn visit_stmt(&mut self, node: ast::Stmt) {
        match &node {
            ast::Stmt::Import(import) => self.record_import(import),
            ast::Stmt::ImportFrom(import) => self.record_from_import(import),
            _ => {}
        }
        self.generic_visit_stmt(node);
    }

    fn visit_expr(&mut self, node: ast::Expr) {
        if let ast::Expr::Call(call) = &node {
            self.inspect_call(call);
        }
        self.generic_visit_expr(node);
    }
}

fn callable_name(expr: &ast::Expr) -> Option<String> {
    dotted_expr(expr)
}

fn dotted_expr(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::Name(name) => Some(name.id.to_string()),
        ast::Expr::Attribute(attribute) => {
            let prefix = dotted_expr(&attribute.value)?;
            Some(format!("{prefix}.{}", attribute.attr))
        }
        _ => None,
    }
}

/// AST visitor that finds names, attributes and string constants that could
/// address a registered composable.
struct ReferenceVisitor<'a> {
    keys: &'a HashMap<String, Vec<ComposableKey>>,
    module_keys: &'a HashMap<String, Vec<ComposableKey>>,
    found: &'a mut HashSet<ComposableKey>,
}

impl ReferenceVisitor<'_> {
    fn record_with(
        found: &mut HashSet<ComposableKey>,
        map: &HashMap<String, Vec<ComposableKey>>,
        text: &str,
    ) {
        if let Some(keys) = map.get(text) {
            for key in keys {
                found.insert(key.clone());
            }
        }
    }

    fn record_text(&mut self, text: &str) {
        Self::record_with(self.found, self.keys, text);
    }

    fn record_module_text(&mut self, text: &str) {
        Self::record_with(self.found, self.module_keys, text);
    }

    fn record_dotted(&mut self, path: &str) {
        self.record_text(path);
        self.record_module_text(path);
        if let Some((_, last)) = path.rsplit_once('.') {
            self.record_text(last);
        }
    }
}

impl Visitor for ReferenceVisitor<'_> {
    fn visit_expr(&mut self, node: ast::Expr) {
        match &node {
            ast::Expr::Constant(constant) => {
                if let ast::Constant::Str(value) = &constant.value {
                    self.record_text(value);
                    self.record_module_text(value);
                }
            }
            ast::Expr::Name(name) => {
                self.record_text(name.id.as_str());
            }
            ast::Expr::Attribute(_) => {
                if let Some(path) = dotted_expr(&node) {
                    self.record_dotted(&path);
                }
            }
            _ => {}
        }
        self.generic_visit_expr(node);
    }
}

fn filter_module_class_methods(
    stmts: &mut [Stmt],
    module_key: &str,
    reachable_classes: &HashSet<(String, String)>,
    kept: &[bool],
) {
    for stmt in stmts {
        match &mut stmt.kind {
            StmtKind::ClassDef { name, methods, .. } => {
                if !reachable_classes.contains(&(module_key.to_string(), name.clone())) {
                    methods.retain(|method| {
                        kept.get(method.function as usize).copied().unwrap_or(false)
                    });
                }
            }
            StmtKind::If {
                then_body,
                else_body,
                ..
            }
            | StmtKind::While {
                body: then_body,
                else_body,
                ..
            }
            | StmtKind::ForRange {
                body: then_body,
                else_body,
                ..
            }
            | StmtKind::ForEach {
                body: then_body,
                else_body,
                ..
            } => {
                filter_module_class_methods(then_body, module_key, reachable_classes, kept);
                filter_module_class_methods(else_body, module_key, reachable_classes, kept);
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            }
            | StmtKind::TryStar {
                body,
                handlers,
                else_body,
                finally_body,
            } => {
                filter_module_class_methods(body, module_key, reachable_classes, kept);
                for handler in handlers {
                    filter_module_class_methods(
                        &mut handler.body,
                        module_key,
                        reachable_classes,
                        kept,
                    );
                }
                filter_module_class_methods(else_body, module_key, reachable_classes, kept);
                filter_module_class_methods(finally_body, module_key, reachable_classes, kept);
            }
            _ => {}
        }
    }
}

fn mirror_statement_removed(stmt: &Stmt, skip: &MirrorSkip<'_>, kept: &[bool]) -> bool {
    match &stmt.kind {
        StmtKind::GlobalSet {
            module,
            name,
            value,
        } => {
            if module != skip.module_key {
                return false;
            }
            let ExprKind::FunctionRef(id) = &value.kind else {
                return false;
            };
            skip.top_level.get(name) == Some(id)
                && kept.get(*id as usize).is_some_and(|kept| !*kept)
        }
        StmtKind::SetAttr { object, name, .. }
            if name == "__annotations__" || name == "__type_params__" =>
        {
            let ExprKind::GlobalGet {
                module,
                name: global_name,
            } = &object.kind
            else {
                return false;
            };
            if module != skip.module_key {
                return false;
            }
            skip.top_level
                .get(global_name)
                .is_some_and(|id| kept.get(*id as usize).is_some_and(|kept| !*kept))
        }
        _ => false,
    }
}

fn is_mirror_statement(stmt: &Stmt, skip: &MirrorSkip<'_>) -> bool {
    match &stmt.kind {
        StmtKind::GlobalSet {
            module,
            name,
            value,
        } => {
            if module != skip.module_key {
                return false;
            }
            let ExprKind::FunctionRef(id) = &value.kind else {
                return false;
            };
            skip.top_level.get(name) == Some(id)
        }
        StmtKind::SetAttr { object, name, .. }
            if name == "__annotations__" || name == "__type_params__" =>
        {
            let ExprKind::GlobalGet {
                module,
                name: global_name,
            } = &object.kind
            else {
                return false;
            };
            module == skip.module_key && skip.top_level.contains_key(global_name)
        }
        _ => false,
    }
}

fn walk_body<'a>(
    body: &'a [Stmt],
    mirror: Option<&MirrorSkip<'a>>,
    module_body: bool,
    sink: &mut impl FnMut(Use<'a>),
) {
    for stmt in body {
        if let Some(skip) = mirror {
            if is_mirror_statement(stmt, skip) {
                continue;
            }
        }
        walk_stmt(stmt, module_body, sink);
    }
}

fn walk_stmt<'a>(stmt: &'a Stmt, module_body: bool, sink: &mut impl FnMut(Use<'a>)) {
    match &stmt.kind {
        StmtKind::Expr(expr) => walk_expr(expr, sink),
        StmtKind::Assign { value, .. }
        | StmtKind::CellAssign { value, .. }
        | StmtKind::GlobalSet { value, .. }
        | StmtKind::AugAssign { value, .. } => walk_expr(value, sink),
        StmtKind::CellInit { value, .. } => {
            if let Some(value) = value {
                walk_expr(value, sink);
            }
        }
        StmtKind::If {
            cond,
            then_body,
            else_body,
        } => {
            walk_expr(cond, sink);
            for statement in then_body.iter().chain(else_body.iter()) {
                walk_stmt(statement, module_body, sink);
            }
        }
        StmtKind::While {
            cond,
            body,
            else_body,
        } => {
            walk_expr(cond, sink);
            for statement in body.iter().chain(else_body.iter()) {
                walk_stmt(statement, module_body, sink);
            }
        }
        StmtKind::ForRange {
            start,
            stop,
            step,
            body,
            else_body,
            ..
        } => {
            walk_expr(start, sink);
            walk_expr(stop, sink);
            if let Some(step) = step {
                walk_expr(step, sink);
            }
            for statement in body.iter().chain(else_body.iter()) {
                walk_stmt(statement, module_body, sink);
            }
        }
        StmtKind::ForEach {
            iterable,
            body,
            else_body,
            ..
        } => {
            walk_expr(iterable, sink);
            for statement in body.iter().chain(else_body.iter()) {
                walk_stmt(statement, module_body, sink);
            }
        }
        StmtKind::Unpack { targets, value } => {
            for target in targets {
                walk_unpack_target(target, sink);
            }
            walk_expr(value, sink);
        }
        StmtKind::SetSubscript {
            object,
            index,
            value,
        } => {
            walk_expr(object, sink);
            walk_expr(index, sink);
            walk_expr(value, sink);
        }
        StmtKind::SetSlice {
            target,
            start,
            stop,
            step,
            value,
        } => {
            walk_expr(target, sink);
            walk_expr(start, sink);
            walk_expr(stop, sink);
            walk_expr(step, sink);
            walk_expr(value, sink);
        }
        StmtKind::Closure { function, .. } => sink(Use::Function(*function)),
        StmtKind::ClassDef {
            bases,
            metaclass,
            methods,
            attributes,
            ..
        } => {
            for base in bases {
                walk_expr(base, sink);
            }
            if let Some(metaclass) = metaclass {
                walk_expr(metaclass, sink);
            }
            if !module_body {
                for method in methods {
                    sink(Use::Function(method.function));
                }
            }
            for attribute in attributes {
                walk_expr(&attribute.value, sink);
            }
        }
        StmtKind::SetAttr { object, value, .. } => {
            walk_expr(object, sink);
            walk_expr(value, sink);
        }
        StmtKind::Return(value) | StmtKind::Yield { value } => {
            if let Some(value) = value {
                walk_expr(value, sink);
            }
        }
        StmtKind::Break | StmtKind::Continue | StmtKind::Pass => {}
        StmtKind::Raise { msg, cause, .. } => {
            if let Some(msg) = msg {
                walk_expr(msg, sink);
            }
            if let Some(cause) = cause {
                walk_expr(cause, sink);
            }
        }
        StmtKind::Assert { test, msg } => {
            walk_expr(test, sink);
            if let Some(msg) = msg {
                walk_expr(msg, sink);
            }
        }
        StmtKind::Delete { targets } => {
            for target in targets {
                match target {
                    DeleteTarget::Name(_) | DeleteTarget::Cell(_) | DeleteTarget::Global { .. } => {
                    }
                    DeleteTarget::Attr { object, .. } => walk_expr(object, sink),
                    DeleteTarget::Subscript { object, index } => {
                        walk_expr(object, sink);
                        walk_expr(index, sink);
                    }
                    DeleteTarget::Slice {
                        object,
                        start,
                        stop,
                        step,
                    } => {
                        walk_expr(object, sink);
                        walk_expr(start, sink);
                        walk_expr(stop, sink);
                        walk_expr(step, sink);
                    }
                }
            }
        }
        StmtKind::Try {
            body,
            handlers,
            else_body,
            finally_body,
        }
        | StmtKind::TryStar {
            body,
            handlers,
            else_body,
            finally_body,
        } => {
            walk_stmts_all(body, handlers, else_body, finally_body, module_body, sink);
        }
    }
}

fn walk_stmts_all<'a>(
    body: &'a [Stmt],
    handlers: &'a [Handler],
    else_body: &'a [Stmt],
    finally_body: &'a [Stmt],
    module_body: bool,
    sink: &mut impl FnMut(Use<'a>),
) {
    for statement in body {
        walk_stmt(statement, module_body, sink);
    }
    for handler in handlers {
        if let Some(exc_expr) = &handler.exc_expr {
            walk_expr(exc_expr, sink);
        }
        for statement in &handler.body {
            walk_stmt(statement, module_body, sink);
        }
    }
    for statement in else_body.iter().chain(finally_body.iter()) {
        walk_stmt(statement, module_body, sink);
    }
}

fn walk_unpack_target<'a>(target: &'a UnpackTarget, sink: &mut impl FnMut(Use<'a>)) {
    match target {
        UnpackTarget::Name(_) | UnpackTarget::Cell(_) | UnpackTarget::Global { .. } => {}
        UnpackTarget::Star(inner) => walk_unpack_target(inner, sink),
        UnpackTarget::Attr { object, .. } => walk_expr(object, sink),
        UnpackTarget::Subscript { object, index } => {
            walk_expr(object, sink);
            walk_expr(index, sink);
        }
        UnpackTarget::Nested(targets) => {
            for target in targets {
                walk_unpack_target(target, sink);
            }
        }
    }
}

fn walk_expr<'a>(expr: &'a Expr, sink: &mut impl FnMut(Use<'a>)) {
    match &expr.kind {
        ExprKind::Const(hydro_ir::Const::Global { module, name }) => {
            sink(Use::Global(module, name));
        }
        ExprKind::Const(_)
        | ExprKind::Local(_)
        | ExprKind::CellGet(_)
        | ExprKind::BuiltinRef(_)
        | ExprKind::ExceptionClass(_)
        | ExprKind::ModuleRef { .. }
        | ExprKind::ExtensionModuleRef { .. }
        | ExprKind::DeferredImport { .. }
        | ExprKind::ExtensionAttr { .. } => {}
        ExprKind::FunctionRef(id) => sink(Use::Function(*id)),
        ExprKind::GlobalGet { module, name } => sink(Use::Global(module, name)),
        ExprKind::ModuleAttr { module, name } => sink(Use::ModuleAttr(module, name)),
        ExprKind::CellSet { value, .. }
        | ExprKind::NamedExpr { value, .. }
        | ExprKind::GlobalSet { value, .. } => walk_expr(value, sink),
        ExprKind::StrBuilderNew { init } => walk_expr(init, sink),
        ExprKind::StrBuilderAppend { builder, value } => {
            walk_expr(builder, sink);
            walk_expr(value, sink);
        }
        ExprKind::StrBuilderFinish { builder } => walk_expr(builder, sink),
        ExprKind::Bin { lhs, rhs, .. }
        | ExprKind::BoolOp { lhs, rhs, .. }
        | ExprKind::Subscript {
            object: lhs,
            index: rhs,
        } => {
            walk_expr(lhs, sink);
            walk_expr(rhs, sink);
        }
        ExprKind::Un { operand, .. } => walk_expr(operand, sink),
        ExprKind::IfExp { test, then, orelse } => {
            walk_expr(test, sink);
            walk_expr(then, sink);
            walk_expr(orelse, sink);
        }
        ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
            for item in items {
                walk_expr(item, sink);
            }
        }
        ExprKind::Dict(pairs) => {
            for (key, value) in pairs {
                walk_expr(key, sink);
                walk_expr(value, sink);
            }
        }
        ExprKind::Slice {
            object,
            start,
            stop,
            step,
        } => {
            walk_expr(object, sink);
            if let Some(start) = start {
                walk_expr(start, sink);
            }
            if let Some(stop) = stop {
                walk_expr(stop, sink);
            }
            if let Some(step) = step {
                walk_expr(step, sink);
            }
        }
        ExprKind::ModuleCall { args, keywords, .. } => {
            for arg in args {
                walk_expr(arg, sink);
            }
            for (_, value) in keywords {
                walk_expr(value, sink);
            }
        }
        ExprKind::GetAttr { object, .. } => walk_expr(object, sink),
        ExprKind::IndirectCall { callee, args, star } => {
            walk_expr(callee, sink);
            for arg in args {
                walk_expr(arg, sink);
            }
            if let Some(star) = star {
                walk_expr(star, sink);
            }
        }
        ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
            walk_expr(element, sink);
            walk_clauses(clauses, sink);
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            walk_expr(key, sink);
            walk_expr(value, sink);
            walk_clauses(clauses, sink);
        }
        ExprKind::MethodCall {
            object,
            args,
            star,
            keywords,
            double_star,
            ..
        } => {
            walk_expr(object, sink);
            for arg in args {
                walk_expr(arg, sink);
            }
            if let Some(star) = star {
                walk_expr(star, sink);
            }
            for (_, value) in keywords {
                walk_expr(value, sink);
            }
            if let Some(double_star) = double_star {
                walk_expr(double_star, sink);
            }
        }
        ExprKind::Call { callee, args } => {
            if let Callee::Function(id) = callee {
                sink(Use::Function(*id));
            }
            for arg in args {
                walk_expr(arg, sink);
            }
        }
        ExprKind::CallKw {
            callee,
            args,
            keywords,
        } => {
            walk_expr(callee, sink);
            for arg in args {
                walk_expr(arg, sink);
            }
            for (_, value) in keywords {
                walk_expr(value, sink);
            }
        }
        ExprKind::CallFull {
            callee,
            args,
            star,
            keywords,
            double_star,
        } => {
            walk_expr(callee, sink);
            for arg in args {
                walk_expr(arg, sink);
            }
            if let Some(star) = star {
                walk_expr(star, sink);
            }
            for (_, value) in keywords {
                walk_expr(value, sink);
            }
            if let Some(double_star) = double_star {
                walk_expr(double_star, sink);
            }
        }
        ExprKind::ClassCall {
            class,
            init,
            args,
            dynamic_kwargs,
            ..
        } => {
            sink(Use::Function(*init));
            walk_expr(class, sink);
            for arg in args {
                walk_expr(arg, sink);
            }
            if let Some(dynamic_kwargs) = dynamic_kwargs {
                walk_expr(dynamic_kwargs, sink);
            }
        }
        ExprKind::DeferredCall { callee, args } => {
            if let Some(callee) = callee {
                walk_expr(callee, sink);
            }
            for arg in args {
                walk_expr(arg, sink);
            }
        }
        ExprKind::Await { value } | ExprKind::YieldFrom { value } => walk_expr(value, sink),
        ExprKind::Yield { value } => {
            if let Some(value) = value {
                walk_expr(value, sink);
            }
        }
        ExprKind::Template { interpolations, .. } => {
            for interpolation in interpolations {
                walk_expr(&interpolation.value, sink);
                if let Some(format_spec) = &interpolation.format_spec {
                    walk_expr(format_spec, sink);
                }
            }
        }
    }
}

fn walk_clauses<'a>(clauses: &'a [CompClause], sink: &mut impl FnMut(Use<'a>)) {
    for clause in clauses {
        match &clause.target {
            CompTarget::Name(_) => {}
            CompTarget::Unpack(targets) => {
                for target in targets {
                    walk_unpack_target(target, sink);
                }
            }
        }
        walk_expr(&clause.iterable, sink);
        for condition in &clause.conditions {
            walk_expr(condition, sink);
        }
    }
}

fn mapped(map: &[Option<FunctionId>], id: FunctionId) -> FunctionId {
    map.get(id as usize).and_then(|entry| *entry).unwrap_or(id)
}

fn remap_function(function: &mut Function, map: &[Option<FunctionId>]) {
    for param in &mut function.params {
        if let Some(default_expr) = &mut param.default_expr {
            remap_expr(default_expr, map);
        }
    }
    remap_stmts(&mut function.body, map);
}

fn remap_stmts(stmts: &mut [Stmt], map: &[Option<FunctionId>]) {
    for stmt in stmts {
        remap_stmt(stmt, map);
    }
}

fn remap_stmt(stmt: &mut Stmt, map: &[Option<FunctionId>]) {
    match &mut stmt.kind {
        StmtKind::Expr(expr) => remap_expr(expr, map),
        StmtKind::Assign { value, .. }
        | StmtKind::CellAssign { value, .. }
        | StmtKind::GlobalSet { value, .. }
        | StmtKind::AugAssign { value, .. } => remap_expr(value, map),
        StmtKind::CellInit { value, .. } => {
            if let Some(value) = value {
                remap_expr(value, map);
            }
        }
        StmtKind::If {
            cond,
            then_body,
            else_body,
        } => {
            remap_expr(cond, map);
            remap_stmts(then_body, map);
            remap_stmts(else_body, map);
        }
        StmtKind::While {
            cond,
            body,
            else_body,
        } => {
            remap_expr(cond, map);
            remap_stmts(body, map);
            remap_stmts(else_body, map);
        }
        StmtKind::ForRange {
            start,
            stop,
            step,
            body,
            else_body,
            ..
        } => {
            remap_expr(start, map);
            remap_expr(stop, map);
            if let Some(step) = step {
                remap_expr(step, map);
            }
            remap_stmts(body, map);
            remap_stmts(else_body, map);
        }
        StmtKind::ForEach {
            iterable,
            body,
            else_body,
            ..
        } => {
            remap_expr(iterable, map);
            remap_stmts(body, map);
            remap_stmts(else_body, map);
        }
        StmtKind::Unpack { targets, value } => {
            for target in targets {
                remap_unpack_target(target, map);
            }
            remap_expr(value, map);
        }
        StmtKind::SetSubscript {
            object,
            index,
            value,
        } => {
            remap_expr(object, map);
            remap_expr(index, map);
            remap_expr(value, map);
        }
        StmtKind::SetSlice {
            target,
            start,
            stop,
            step,
            value,
        } => {
            remap_expr(target, map);
            remap_expr(start, map);
            remap_expr(stop, map);
            remap_expr(step, map);
            remap_expr(value, map);
        }
        StmtKind::Closure { function, .. } => *function = mapped(map, *function),
        StmtKind::ClassDef {
            bases,
            metaclass,
            methods,
            attributes,
            ..
        } => {
            for base in bases {
                remap_expr(base, map);
            }
            if let Some(metaclass) = metaclass {
                remap_expr(metaclass, map);
            }
            for method in methods {
                method.function = mapped(map, method.function);
            }
            for attribute in attributes {
                remap_expr(&mut attribute.value, map);
            }
        }
        StmtKind::SetAttr { object, value, .. } => {
            remap_expr(object, map);
            remap_expr(value, map);
        }
        StmtKind::Return(value) | StmtKind::Yield { value } => {
            if let Some(value) = value {
                remap_expr(value, map);
            }
        }
        StmtKind::Break | StmtKind::Continue | StmtKind::Pass => {}
        StmtKind::Raise { msg, cause, .. } => {
            if let Some(msg) = msg {
                remap_expr(msg, map);
            }
            if let Some(cause) = cause {
                remap_expr(cause, map);
            }
        }
        StmtKind::Assert { test, msg } => {
            remap_expr(test, map);
            if let Some(msg) = msg {
                remap_expr(msg, map);
            }
        }
        StmtKind::Delete { targets } => {
            for target in targets {
                match target {
                    DeleteTarget::Name(_) | DeleteTarget::Cell(_) | DeleteTarget::Global { .. } => {
                    }
                    DeleteTarget::Attr { object, .. } => remap_expr(object, map),
                    DeleteTarget::Subscript { object, index } => {
                        remap_expr(object, map);
                        remap_expr(index, map);
                    }
                    DeleteTarget::Slice {
                        object,
                        start,
                        stop,
                        step,
                    } => {
                        remap_expr(object, map);
                        remap_expr(start, map);
                        remap_expr(stop, map);
                        remap_expr(step, map);
                    }
                }
            }
        }
        StmtKind::Try {
            body,
            handlers,
            else_body,
            finally_body,
        }
        | StmtKind::TryStar {
            body,
            handlers,
            else_body,
            finally_body,
        } => {
            remap_stmts(body, map);
            for handler in handlers {
                if let Some(exc_expr) = &mut handler.exc_expr {
                    remap_expr(exc_expr, map);
                }
                remap_stmts(&mut handler.body, map);
            }
            remap_stmts(else_body, map);
            remap_stmts(finally_body, map);
        }
    }
}

fn remap_unpack_target(target: &mut UnpackTarget, map: &[Option<FunctionId>]) {
    match target {
        UnpackTarget::Name(_) | UnpackTarget::Cell(_) | UnpackTarget::Global { .. } => {}
        UnpackTarget::Star(inner) => remap_unpack_target(inner, map),
        UnpackTarget::Attr { object, .. } => remap_expr(object, map),
        UnpackTarget::Subscript { object, index } => {
            remap_expr(object, map);
            remap_expr(index, map);
        }
        UnpackTarget::Nested(targets) => {
            for target in targets {
                remap_unpack_target(target, map);
            }
        }
    }
}

fn remap_expr(expr: &mut Expr, map: &[Option<FunctionId>]) {
    match &mut expr.kind {
        ExprKind::Const(_)
        | ExprKind::Local(_)
        | ExprKind::CellGet(_)
        | ExprKind::BuiltinRef(_)
        | ExprKind::ExceptionClass(_)
        | ExprKind::ModuleRef { .. }
        | ExprKind::ExtensionModuleRef { .. }
        | ExprKind::DeferredImport { .. }
        | ExprKind::ModuleAttr { .. }
        | ExprKind::GlobalGet { .. }
        | ExprKind::ExtensionAttr { .. } => {}
        ExprKind::FunctionRef(id) => *id = mapped(map, *id),
        ExprKind::CellSet { value, .. }
        | ExprKind::NamedExpr { value, .. }
        | ExprKind::GlobalSet { value, .. } => remap_expr(value, map),
        ExprKind::StrBuilderNew { init } => remap_expr(init, map),
        ExprKind::StrBuilderAppend { builder, value } => {
            remap_expr(builder, map);
            remap_expr(value, map);
        }
        ExprKind::StrBuilderFinish { builder } => remap_expr(builder, map),
        ExprKind::Bin { lhs, rhs, .. }
        | ExprKind::BoolOp { lhs, rhs, .. }
        | ExprKind::Subscript {
            object: lhs,
            index: rhs,
        } => {
            remap_expr(lhs, map);
            remap_expr(rhs, map);
        }
        ExprKind::Un { operand, .. } => remap_expr(operand, map),
        ExprKind::IfExp { test, then, orelse } => {
            remap_expr(test, map);
            remap_expr(then, map);
            remap_expr(orelse, map);
        }
        ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
            for item in items {
                remap_expr(item, map);
            }
        }
        ExprKind::Dict(pairs) => {
            for (key, value) in pairs {
                remap_expr(key, map);
                remap_expr(value, map);
            }
        }
        ExprKind::Slice {
            object,
            start,
            stop,
            step,
        } => {
            remap_expr(object, map);
            if let Some(start) = start {
                remap_expr(start, map);
            }
            if let Some(stop) = stop {
                remap_expr(stop, map);
            }
            if let Some(step) = step {
                remap_expr(step, map);
            }
        }
        ExprKind::ModuleCall { args, keywords, .. } => {
            for arg in args {
                remap_expr(arg, map);
            }
            for (_, value) in keywords {
                remap_expr(value, map);
            }
        }
        ExprKind::GetAttr { object, .. } => remap_expr(object, map),
        ExprKind::IndirectCall { callee, args, star } => {
            remap_expr(callee, map);
            for arg in args {
                remap_expr(arg, map);
            }
            if let Some(star) = star {
                remap_expr(star, map);
            }
        }
        ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
            remap_expr(element, map);
            remap_clauses(clauses, map);
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            remap_expr(key, map);
            remap_expr(value, map);
            remap_clauses(clauses, map);
        }
        ExprKind::MethodCall {
            object,
            args,
            star,
            keywords,
            double_star,
            ..
        } => {
            remap_expr(object, map);
            for arg in args {
                remap_expr(arg, map);
            }
            if let Some(star) = star {
                remap_expr(star, map);
            }
            for (_, value) in keywords {
                remap_expr(value, map);
            }
            if let Some(double_star) = double_star {
                remap_expr(double_star, map);
            }
        }
        ExprKind::Call { callee, args } => {
            if let Callee::Function(id) = callee {
                *id = mapped(map, *id);
            }
            for arg in args {
                remap_expr(arg, map);
            }
        }
        ExprKind::CallKw {
            callee,
            args,
            keywords,
        } => {
            remap_expr(callee, map);
            for arg in args {
                remap_expr(arg, map);
            }
            for (_, value) in keywords {
                remap_expr(value, map);
            }
        }
        ExprKind::CallFull {
            callee,
            args,
            star,
            keywords,
            double_star,
        } => {
            remap_expr(callee, map);
            for arg in args {
                remap_expr(arg, map);
            }
            if let Some(star) = star {
                remap_expr(star, map);
            }
            for (_, value) in keywords {
                remap_expr(value, map);
            }
            if let Some(double_star) = double_star {
                remap_expr(double_star, map);
            }
        }
        ExprKind::ClassCall {
            class,
            init,
            args,
            dynamic_kwargs,
            ..
        } => {
            *init = mapped(map, *init);
            remap_expr(class, map);
            for arg in args {
                remap_expr(arg, map);
            }
            if let Some(dynamic_kwargs) = dynamic_kwargs {
                remap_expr(dynamic_kwargs, map);
            }
        }
        ExprKind::DeferredCall { callee, args } => {
            if let Some(callee) = callee {
                remap_expr(callee, map);
            }
            for arg in args {
                remap_expr(arg, map);
            }
        }
        ExprKind::Await { value } | ExprKind::YieldFrom { value } => remap_expr(value, map),
        ExprKind::Yield { value } => {
            if let Some(value) = value {
                remap_expr(value, map);
            }
        }
        ExprKind::Template { interpolations, .. } => {
            for interpolation in interpolations {
                remap_expr(&mut interpolation.value, map);
                if let Some(format_spec) = &mut interpolation.format_spec {
                    remap_expr(format_spec, map);
                }
            }
        }
    }
}

fn remap_clauses(clauses: &mut [CompClause], map: &[Option<FunctionId>]) {
    for clause in clauses {
        match &mut clause.target {
            CompTarget::Name(_) => {}
            CompTarget::Unpack(targets) => {
                for target in targets {
                    remap_unpack_target(target, map);
                }
            }
        }
        remap_expr(&mut clause.iterable, map);
        for condition in &mut clause.conditions {
            remap_expr(condition, map);
        }
    }
}

fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if (character as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => out.push(character),
        }
    }
    out
}

fn parse_report(source: &str) -> Option<PrunedReport> {
    let mut report = PrunedReport {
        version: PrunedReport::VERSION,
        kept: Vec::new(),
        removed: Vec::new(),
    };
    let mut current: Option<bool> = None;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.contains("\"kept\"") {
            current = Some(true);
            continue;
        }
        if trimmed.contains("\"removed\"") {
            current = Some(false);
            continue;
        }
        if let Some(version) = trimmed.strip_prefix("\"version\":") {
            let value = version.trim().trim_end_matches(',');
            report.version = value.parse().ok()?;
            continue;
        }
        let Some(in_kept) = current else {
            continue;
        };
        if !trimmed.starts_with('{') {
            continue;
        }
        let object = trimmed.trim_end_matches(',');
        let name = json_field(object, "name")?;
        let file = json_field(object, "file")?;
        let reason = json_field(object, "reason")?;
        let entry = PrunedFunction { name, file, reason };
        if in_kept {
            report.kept.push(entry);
        } else {
            report.removed.push(entry);
        }
    }
    report.sort();
    Some(report)
}

fn json_field(object: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\": \"");
    let start = object.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = object[start..].chars();
    while let Some(character) = chars.next() {
        match character {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            },
            character => out.push(character),
        }
    }
    None
}
