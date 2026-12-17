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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use hydro_ir::{
    Builtin, Callee, CompClause, CompTarget, DeleteTarget, Expr, ExprKind, Function, FunctionId,
    Handler, LocalId, Program, Stmt, StmtKind, UnpackTarget,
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
    Local(LocalId),
}

struct MirrorSkip<'a> {
    module_key: &'a str,
    top_level: &'a HashMap<String, FunctionId>,
    class_targets: &'a HashSet<LocalId>,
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
    let mut composable_keys: HashMap<String, Vec<ComposableKey>> = HashMap::new();
    let mut composable_module_keys: HashMap<String, Vec<ComposableKey>> = HashMap::new();
    let mut registry_functions: BTreeSet<(String, String)> = BTreeSet::new();
    let mut composable_targets: HashMap<ComposableKey, FunctionId> = HashMap::new();
    let loaded_by_name: HashMap<&str, usize> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| (unit.name.as_str(), index))
        .collect();
    // Imports in every loaded module and in lazily importable source modules
    // (nested/deferred stdlib imports that the runtime loads from source) are
    // roots/edges of the reachability graph, even when the importing code has
    // no IR reference to the bound name.
    let scanned_imports = scan_import_references(units, request.root, &loaded_by_name);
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

    // Per-unit address references and structural roots.
    let mut star_consumed: HashSet<String> = units
        .iter()
        .flat_map(|unit| unit.star_imports.iter().cloned())
        .collect();
    star_consumed.extend(scanned_imports.star_modules.iter().cloned());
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
    let mut referenced: HashSet<ComposableKey> = HashSet::new();
    let mut unit_extra_roots: Vec<Vec<(FunctionId, &'static str)>> = vec![Vec::new(); units.len()];
    let mut unit_keep_classes: Vec<HashSet<String>> = vec![HashSet::new(); units.len()];
    let mut unit_class_reasons: Vec<HashMap<String, &'static str>> =
        vec![HashMap::new(); units.len()];
    let mut unit_decorated_methods: Vec<Vec<(String, String)>> = vec![Vec::new(); units.len()];
    for (unit_index, unit) in units.iter().enumerate() {
        let mut references = ReferenceVisitor {
            keys: &composable_keys,
            module_keys: &composable_module_keys,
            found: &mut referenced,
        };
        for statement in &unit.module.body {
            references.visit_stmt(statement.clone());
        }

        // Decorated definitions, module protocol hooks and `__all__` entries
        // of star-imported modules stay. Class dunders are handled with their
        // class below.
        let mut styled = ModuleConstructs::default();
        collect_module_constructs(&unit.module.body, &mut styled);
        let star_imported = star_consumed.contains(&unit.name);
        for (name, id) in &unit_top_level[unit_index] {
            if styled.decorated.contains(name) {
                unit_extra_roots[unit_index].push((*id, "decorator"));
            }
            if is_module_protocol_dunder(name) || name == "load_tests" {
                unit_extra_roots[unit_index].push((*id, "dunder"));
            }
            if star_imported && styled.all_names.contains(name) {
                unit_extra_roots[unit_index].push((*id, "__all__"));
            }
            if star_imported && !styled.all_declared && !name.starts_with('_') {
                unit_extra_roots[unit_index].push((*id, "__all__"));
            }
            if unit.name.starts_with("composables.decorators") {
                unit_extra_roots[unit_index].push((*id, "decorator"));
            }
        }
        for class_name in &styled.keep_all_classes {
            unit_keep_classes[unit_index].insert(class_name.clone());
            unit_class_reasons[unit_index].insert(class_name.clone(), "decorator");
        }
        if star_imported {
            for class_name in styled.class_names {
                if (styled.all_names.contains(&class_name) || !styled.all_declared)
                    && (!class_name.starts_with('_') || styled.all_names.contains(&class_name))
                {
                    unit_keep_classes[unit_index].insert(class_name.clone());
                    unit_class_reasons[unit_index]
                        .entry(class_name)
                        .or_insert("__all__");
                }
            }
        }
        unit_decorated_methods[unit_index] = styled.decorated_methods;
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
            for (_method_name, method_id) in methods {
                push_unique(class_methods.entry(key.clone()).or_default(), method_id);
                method_to_class.insert(method_id, key.clone());
            }
        }
    }
    for (unit_index, decorated_methods) in unit_decorated_methods.iter().enumerate() {
        let module_key = &unit_module_keys[unit_index];
        if decorated_methods.is_empty() {
            continue;
        }
        let mut defs = Vec::new();
        collect_ir_class_defs(
            &program.functions[unit_ranges[unit_index].0].body,
            &mut defs,
        );
        for (class_name, method_name) in decorated_methods {
            if let Some((_, methods)) = defs.iter().find(|(name, _)| name == class_name) {
                if let Some((_, method_id)) = methods.iter().find(|(name, _)| name == method_name) {
                    unit_extra_roots[unit_index].push((*method_id, "decorator"));
                    let _ = module_key;
                }
            }
        }
    }
    for (unit_index, names) in unit_keep_classes.iter().enumerate() {
        let module_key = &unit_module_keys[unit_index];
        for name in names {
            let reason = unit_class_reasons[unit_index]
                .get(name)
                .copied()
                .unwrap_or("decorator");
            if let Some(methods) = class_methods.get(&(module_key.clone(), name.clone())) {
                for &method in methods {
                    unit_extra_roots[unit_index].push((method, reason));
                }
            }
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

    // Module initializers run only when the module is actually imported by
    // reachable code. A nested import linked ahead of lowering keeps its
    // initializer only when the enclosing function is reachable.
    let nested_imports: Vec<HashMap<String, Vec<usize>>> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| collect_nested_imports(unit, index == entry_index, &loaded_by_name))
        .collect();
    let unit_names: Vec<String> = units.iter().map(|unit| unit.name.clone()).collect();
    let hard_deps: Vec<Vec<usize>> = units
        .iter()
        .map(|unit| {
            let deferred: HashSet<usize> = unit.deferred_deps.iter().copied().collect();
            let mut deps: Vec<usize> = unit
                .deps
                .iter()
                .copied()
                .filter(|index| *index < units.len() && !deferred.contains(index))
                .collect();
            for late in &unit.late {
                if let Some(&index) = loaded_by_name.get(late.as_str()) {
                    push_unique(&mut deps, index);
                }
            }
            deps
        })
        .collect();
    let mut unit_initializers: Vec<Vec<FunctionId>> = vec![Vec::new(); units.len()];
    for &initializer in &program.initializers {
        if let Some(entry) = meta.get(initializer as usize) {
            if entry.unit < unit_initializers.len() {
                unit_initializers[entry.unit].push(initializer);
            }
        }
    }
    let mut unit_needed: Vec<bool> = vec![false; units.len()];

    fn collect_class_locals(
        body: &[Stmt],
        module_key: &str,
        out: &mut HashMap<LocalId, (String, String)>,
        targets: &mut HashSet<LocalId>,
    ) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::ClassDef { target, name, .. } => {
                    out.insert(*target, (module_key.to_string(), name.clone()));
                    targets.insert(*target);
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
                    collect_class_locals(then_body, module_key, out, targets);
                    collect_class_locals(else_body, module_key, out, targets);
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
                    collect_class_locals(body, module_key, out, targets);
                    for handler in handlers {
                        collect_class_locals(&handler.body, module_key, out, targets);
                    }
                    collect_class_locals(else_body, module_key, out, targets);
                    collect_class_locals(finally_body, module_key, out, targets);
                }
                _ => {}
            }
        }
    }
    let mut function_class_locals: HashMap<(FunctionId, LocalId), (String, String)> =
        HashMap::new();
    let mut unit_class_targets: Vec<HashSet<LocalId>> = vec![HashSet::new(); units.len()];
    for (unit_index, &(start, _)) in unit_ranges.iter().enumerate() {
        let module_key = &unit_module_keys[unit_index];
        let mut module_targets = HashSet::new();
        let mut module_map = HashMap::new();
        collect_class_locals(
            &program.functions[start].body,
            module_key,
            &mut module_map,
            &mut module_targets,
        );
        for (local, key) in module_map {
            function_class_locals.insert((start as FunctionId, local), key);
        }
        unit_class_targets[unit_index] = module_targets;
    }
    for (index, function) in program.functions.iter().enumerate() {
        let unit_index = meta[index].unit;
        let module_key = &unit_module_keys[unit_index];
        let mut map = HashMap::new();
        let mut targets = HashSet::new();
        collect_class_locals(&function.body, module_key, &mut map, &mut targets);
        for (local, key) in map {
            function_class_locals.insert((index as FunctionId, local), key);
        }
    }

    // Map every `from <module> import <name>` reference from a loaded or
    // lazily importable module onto the compiled definition it names. The
    // target module body stays too, so its runtime global table publishes the
    // definition for source-loaded importers.
    let mut imported_unit_indices: HashSet<usize> = HashSet::new();
    let mut imported_function_targets: BTreeSet<FunctionId> = BTreeSet::new();
    let mut imported_class_keys: HashSet<(String, String)> = HashSet::new();
    for module in &star_consumed {
        if let Some(&index) = loaded_by_name.get(module.as_str()) {
            imported_unit_indices.insert(index);
        }
    }
    for (module, member) in &scanned_imports.from_members {
        if let Some(&index) = loaded_by_name.get(module.as_str()) {
            imported_unit_indices.insert(index);
            let module_key = &unit_module_keys[index];
            if let Some(ids) = global_targets.get(&(module_key.clone(), member.clone())) {
                imported_function_targets.extend(ids.iter().copied());
            }
            let class_key = (module_key.clone(), member.clone());
            if class_methods.contains_key(&class_key) {
                imported_class_keys.insert(class_key);
            }
        }
        let submodule = format!("{module}.{member}");
        if let Some(&index) = loaded_by_name.get(submodule.as_str()) {
            imported_unit_indices.insert(index);
        }
    }

    // Seed roots and run a fixed-point reachability walk over the typed IR.
    let mut kept: Vec<bool> = vec![false; function_count];
    let mut reasons: Vec<Option<String>> = vec![None; function_count];
    let mut queue: Vec<FunctionId> = Vec::new();

    enqueue(program.main, "entry", &mut kept, &mut reasons, &mut queue);
    for key in &referenced {
        if let Some(&id) = composable_targets.get(key) {
            enqueue(id, "address reference", &mut kept, &mut reasons, &mut queue);
        }
    }
    let mut reachable_classes: HashSet<(String, String)> = HashSet::new();
    for &unit_index in &imported_unit_indices {
        mark_unit_needed(
            unit_index,
            &hard_deps,
            &unit_names,
            &unit_initializers,
            &unit_extra_roots,
            &mut unit_needed,
            &mut kept,
            &mut reasons,
            &mut queue,
        );
    }
    for &id in &imported_function_targets {
        enqueue(id, "reachable", &mut kept, &mut reasons, &mut queue);
    }
    for class_key in &imported_class_keys {
        if reachable_classes.insert(class_key.clone()) {
            if let Some(methods) = class_methods.get(class_key) {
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
        if let Some(unit) = unit_info {
            mark_unit_needed(
                unit,
                &hard_deps,
                &unit_names,
                &unit_initializers,
                &unit_extra_roots,
                &mut unit_needed,
                &mut kept,
                &mut reasons,
                &mut queue,
            );
            if let Some(targets) = nested_imports[unit].get(&function.name) {
                for &target in targets {
                    mark_unit_needed(
                        target,
                        &hard_deps,
                        &unit_names,
                        &unit_initializers,
                        &unit_extra_roots,
                        &mut unit_needed,
                        &mut kept,
                        &mut reasons,
                        &mut queue,
                    );
                }
            }
        }
        let mirror = unit_info
            .filter(|_unit| is_module_body)
            .map(|unit| MirrorSkip {
                module_key: &unit_module_keys[unit],
                top_level: &unit_top_level[unit],
                class_targets: &unit_class_targets[unit],
            });
        let mut uses: Vec<usize> = Vec::new();
        let mut globals: Vec<(String, String)> = Vec::new();
        let mut local_uses: Vec<LocalId> = Vec::new();
        for param in &function.params {
            if let Some(default_expr) = &param.default_expr {
                walk_expr(default_expr, &mut |use_ref| match use_ref {
                    Use::Function(target) => uses.push(target as usize),
                    Use::Global(module, name) | Use::ModuleAttr(module, name) => {
                        globals.push((module.to_string(), name.to_string()));
                    }
                    Use::Local(local) => local_uses.push(local),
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
                Use::Local(local) => local_uses.push(local),
            },
        );
        let dynamics = analyze_dynamic_effects(
            function,
            &meta[id as usize].name,
            meta[id as usize].unit,
            is_module_body,
            units,
            unit_module_keys,
            &is_project_unit,
        );
        for (module, name) in dynamics.module_attr_uses {
            globals.push((module, name));
        }
        for target in &dynamics.namespace_modules {
            let target_unit = unit_module_keys
                .iter()
                .position(|key| key == target)
                .or_else(|| match_loaded_unit(target, units));
            if let Some(target_unit) = target_unit {
                mark_unit_needed(
                    target_unit,
                    &hard_deps,
                    &unit_names,
                    &unit_initializers,
                    &unit_extra_roots,
                    &mut unit_needed,
                    &mut kept,
                    &mut reasons,
                    &mut queue,
                );
            }
            keep_module_namespace(
                target,
                units,
                unit_module_keys,
                unit_top_level,
                &global_targets,
                &class_methods,
                &meta,
                &mut kept,
                &mut reasons,
                &mut queue,
                &mut reachable_classes,
            );
        }
        if dynamics.project_fallback {
            for (unit_index, is_project) in is_project_unit.iter().enumerate() {
                if !*is_project {
                    continue;
                }
                let (start, end) = unit_ranges[unit_index];
                for target in start..end {
                    enqueue(
                        target as FunctionId,
                        "dynamic access keeps module",
                        &mut kept,
                        &mut reasons,
                        &mut queue,
                    );
                }
            }
        }
        for local in local_uses {
            if let Some(class_key) = function_class_locals.get(&(id, local)).cloned() {
                if class_methods.contains_key(&class_key)
                    && reachable_classes.insert(class_key.clone())
                {
                    if let Some(methods) = class_methods.get(&class_key) {
                        for &method in methods {
                            uses.push(method as usize);
                        }
                    }
                }
            }
        }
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
    let ir_bytes: Vec<u64> = program
        .functions
        .iter()
        .map(|function| format!("{function:?}").len() as u64)
        .collect();
    let mut kept_entries = Vec::new();
    let mut removed_entries = Vec::new();
    let mut size_rows: Vec<SizeRow> = Vec::with_capacity(function_count);
    let mut next_index = 0usize;
    for (index, function_meta) in meta.iter().enumerate() {
        let reason = if kept[index] {
            reasons[index]
                .clone()
                .unwrap_or_else(|| "reachable".to_string())
        } else {
            "unreachable".to_string()
        };
        let entry = PrunedFunction {
            name: function_meta.name.clone(),
            file: function_meta.file.clone(),
            reason: reason.clone(),
        };
        if kept[index] {
            kept_entries.push(entry);
            size_rows.push(SizeRow {
                index: Some(next_index),
                name: function_meta.name.clone(),
                file: function_meta.file.clone(),
                reason,
                kept: true,
                ir_bytes: ir_bytes.get(index).copied().unwrap_or(0),
            });
            next_index += 1;
        } else {
            removed_entries.push(entry);
            size_rows.push(SizeRow {
                index: None,
                name: function_meta.name.clone(),
                file: function_meta.file.clone(),
                reason,
                kept: false,
                ir_bytes: ir_bytes.get(index).copied().unwrap_or(0),
            });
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
            kept_entries.push(entry.clone());
            size_rows.push(SizeRow {
                index: None,
                name: entry.name,
                file: entry.file,
                reason: entry.reason,
                kept: true,
                ir_bytes: 0,
            });
        } else {
            removed_entries.push(entry.clone());
            size_rows.push(SizeRow {
                index: None,
                name: entry.name,
                file: entry.file,
                reason: entry.reason,
                kept: false,
                ir_bytes: 0,
            });
        }
    }

    let report = PrunedReport::new(kept_entries, removed_entries);
    let _ = report.write(request.root);
    write_size_reports(request.root, &size_rows);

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
                class_targets: &unit_class_targets[unit],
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
        initializers: program
            .initializers
            .into_iter()
            .filter_map(|id| old_to_new.get(id as usize).and_then(|mapped| *mapped))
            .collect(),
    }
}

struct SizeRow {
    index: Option<usize>,
    name: String,
    file: String,
    reason: String,
    kept: bool,
    ir_bytes: u64,
}

fn tsv_field(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '\t' | '\n' | '\r' => ' ',
            other => other,
        })
        .collect()
}

#[derive(Default)]
struct SizeModuleTotals {
    kept_functions: u64,
    removed_functions: u64,
    code_bytes: u64,
    removed_code_bytes: u64,
    reasons: BTreeMap<String, (u64, u64)>,
}

fn write_size_reports(root: &Path, rows: &[SizeRow]) {
    let directory = root.join(".hydro").join("graphs");
    if fs::create_dir_all(&directory).is_err() {
        return;
    }
    let mut map = String::new();
    for row in rows {
        let index = row
            .index
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-1".to_string());
        map.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            index,
            tsv_field(&row.name),
            tsv_field(&row.file),
            tsv_field(&row.reason),
            if row.kept { "kept" } else { "removed" },
            row.ir_bytes
        ));
    }
    let _ = fs::write(directory.join(".pruned-map.tsv"), map);

    let mut modules: BTreeMap<String, SizeModuleTotals> = BTreeMap::new();
    let mut reasons: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut total_kept = 0u64;
    let mut total_removed = 0u64;
    let mut total_code = 0u64;
    let mut removed_code = 0u64;
    for row in rows {
        let module = modules.entry(row.file.clone()).or_default();
        if row.kept {
            total_kept += 1;
            total_code += row.ir_bytes;
            module.kept_functions += 1;
            module.code_bytes += row.ir_bytes;
            let reason = reasons.entry(row.reason.clone()).or_default();
            reason.0 += 1;
            reason.1 += row.ir_bytes;
            let module_reason = module.reasons.entry(row.reason.clone()).or_default();
            module_reason.0 += 1;
            module_reason.1 += row.ir_bytes;
        } else {
            total_removed += 1;
            removed_code += row.ir_bytes;
            module.removed_functions += 1;
            module.removed_code_bytes += row.ir_bytes;
        }
    }
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"version\": 1,\n");
    out.push_str("  \"kind\": \"ir-estimate\",\n");
    out.push_str("  \"measured\": false,\n");
    out.push_str("  \"object_bytes\": 0,\n");
    out.push_str(&format!("  \"kept_functions\": {total_kept},\n"));
    out.push_str(&format!("  \"removed_functions\": {total_removed},\n"));
    out.push_str(&format!("  \"code_bytes\": {total_code},\n"));
    out.push_str(&format!("  \"removed_code_bytes\": {removed_code},\n"));
    out.push_str("  \"by_reason\": [\n");
    let reason_len = reasons.len();
    for (index, (reason, (count, bytes))) in reasons.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"reason\": \"{}\", \"functions\": {}, \"code_bytes\": {}}}{}\n",
            json_escape(reason),
            count,
            bytes,
            if index + 1 == reason_len { "" } else { "," }
        ));
    }
    out.push_str("  ],\n");
    out.push_str("  \"modules\": [\n");
    let module_len = modules.len();
    for (index, (file, totals)) in modules.iter().enumerate() {
        let mut reasons_text = String::from("{");
        for (reason_index, (reason, (count, bytes))) in totals.reasons.iter().enumerate() {
            if reason_index > 0 {
                reasons_text.push(',');
            }
            reasons_text.push_str(&format!(
                "\"{}\": {{\"functions\": {}, \"code_bytes\": {}}}",
                json_escape(reason),
                count,
                bytes
            ));
        }
        reasons_text.push('}');
        out.push_str(&format!(
            "    {{\"file\": \"{}\", \"kept_functions\": {}, \"removed_functions\": {}, \"code_bytes\": {}, \"removed_code_bytes\": {}, \"kept_reasons\": {}}}{}\n",
            json_escape(file),
            totals.kept_functions,
            totals.removed_functions,
            totals.code_bytes,
            totals.removed_code_bytes,
            reasons_text,
            if index + 1 == module_len { "" } else { "," }
        ));
    }
    out.push_str("  ]\n}\n");
    let _ = fs::write(directory.join("size.json"), out);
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
    let function_count = program.functions.len();
    for (unit_index, &(start, end)) in unit_ranges.iter().enumerate() {
        let file = relative_file(root, &units[unit_index].display);
        let stop = end.min(function_count);
        for (id, slot) in meta.iter_mut().enumerate().take(stop).skip(start) {
            let function = &program.functions[id];
            *slot = FunctionMeta {
                name: function.name.clone(),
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

fn is_module_protocol_dunder(name: &str) -> bool {
    matches!(name, "__getattr__" | "__dir__" | "__init_subclass__")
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
    all_declared: bool,
    class_names: HashSet<String>,
    keep_all_classes: HashSet<String>,
    decorated_methods: Vec<(String, String)>,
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
                            out.decorated_methods
                                .push((class_name.clone(), function.name.to_string()));
                        }
                        ast::Stmt::AsyncFunctionDef(function)
                            if !function.decorator_list.is_empty() =>
                        {
                            out.decorated_methods
                                .push((class_name.clone(), function.name.to_string()));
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
                    out.all_declared = true;
                    collect_string_names(&assign.value, &mut out.all_names);
                }
            }
            ast::Stmt::AugAssign(assign) => {
                if matches!(&*assign.target, ast::Expr::Name(name) if name.id.as_str() == "__all__")
                {
                    out.all_declared = true;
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

fn resolve_import_module(unit: &LoadedModule, module: &str, level: usize) -> String {
    resolve_import_module_parts(&unit.name, &unit.package, module, level)
}

fn resolve_import_module_parts(name: &str, package: &str, module: &str, level: usize) -> String {
    if level == 0 {
        return module.to_string();
    }
    let base_package = if name == "__main__" {
        package.to_string()
    } else if name == package {
        name.to_string()
    } else {
        name.rsplit_once('.')
            .map(|(package, _)| package.to_string())
            .unwrap_or_else(|| package.to_string())
    };
    let mut parts: Vec<&str> = base_package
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
    full
}

#[derive(Debug)]
enum RawImport {
    Module(String),
    From { module: String, member: String },
    Star(String),
}

fn collect_all_imports(
    body: &[ast::Stmt],
    module_name: &str,
    package: &str,
    out: &mut Vec<RawImport>,
) {
    for statement in body {
        match statement {
            ast::Stmt::Import(import) => {
                for alias in &import.names {
                    out.push(RawImport::Module(alias.name.to_string()));
                }
            }
            ast::Stmt::ImportFrom(import) => {
                let level = import.level.map(|level| level.to_u32()).unwrap_or(0) as usize;
                let module = resolve_import_module_parts(
                    module_name,
                    package,
                    import
                        .module
                        .as_ref()
                        .map(|module| module.as_str())
                        .unwrap_or(""),
                    level,
                );
                if module.is_empty() || module == "__future__" {
                    continue;
                }
                for alias in &import.names {
                    let member = alias.name.to_string();
                    if member == "*" {
                        out.push(RawImport::Star(module.clone()));
                    } else {
                        out.push(RawImport::From {
                            module: module.clone(),
                            member,
                        });
                    }
                }
            }
            ast::Stmt::FunctionDef(function) => {
                collect_all_imports(&function.body, module_name, package, out);
            }
            ast::Stmt::AsyncFunctionDef(function) => {
                collect_all_imports(&function.body, module_name, package, out);
            }
            ast::Stmt::ClassDef(class) => {
                collect_all_imports(&class.body, module_name, package, out);
            }
            ast::Stmt::If(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
                collect_all_imports(&statement.orelse, module_name, package, out);
            }
            ast::Stmt::For(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
                collect_all_imports(&statement.orelse, module_name, package, out);
            }
            ast::Stmt::AsyncFor(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
                collect_all_imports(&statement.orelse, module_name, package, out);
            }
            ast::Stmt::While(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
                collect_all_imports(&statement.orelse, module_name, package, out);
            }
            ast::Stmt::With(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
            }
            ast::Stmt::AsyncWith(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
            }
            ast::Stmt::Match(statement) => {
                for case in &statement.cases {
                    collect_all_imports(&case.body, module_name, package, out);
                }
            }
            ast::Stmt::Try(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_all_imports(&handler.body, module_name, package, out);
                }
                collect_all_imports(&statement.orelse, module_name, package, out);
                collect_all_imports(&statement.finalbody, module_name, package, out);
            }
            ast::Stmt::TryStar(statement) => {
                collect_all_imports(&statement.body, module_name, package, out);
                for handler in &statement.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_all_imports(&handler.body, module_name, package, out);
                }
                collect_all_imports(&statement.orelse, module_name, package, out);
                collect_all_imports(&statement.finalbody, module_name, package, out);
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct ImportReferences {
    from_members: BTreeSet<(String, String)>,
    star_modules: BTreeSet<String>,
}

fn enqueue_lazy_candidate(
    name: &str,
    loaded_by_name: &HashMap<&str, usize>,
    seen: &mut HashSet<String>,
    pending: &mut Vec<String>,
) {
    if name.is_empty() || seen.contains(name) || loaded_by_name.contains_key(name) {
        return;
    }
    // Native-only modules are served by the runtime table; there is no
    // vendored source body to scan.
    if hydro_ir::stdlib::module(name).is_some() && !crate::source_backed_native_submodule(name) {
        return;
    }
    seen.insert(name.to_string());
    pending.push(name.to_string());
}

fn absorb_raw_imports(
    raw: &[RawImport],
    refs: &mut ImportReferences,
    loaded_by_name: &HashMap<&str, usize>,
    seen: &mut HashSet<String>,
    pending: &mut Vec<String>,
) {
    for import in raw {
        match import {
            RawImport::Module(module) => {
                enqueue_lazy_candidate(module, loaded_by_name, seen, pending);
            }
            RawImport::Star(module) => {
                refs.star_modules.insert(module.clone());
                enqueue_lazy_candidate(module, loaded_by_name, seen, pending);
            }
            RawImport::From { module, member } => {
                refs.from_members.insert((module.clone(), member.clone()));
                enqueue_lazy_candidate(module, loaded_by_name, seen, pending);
                enqueue_lazy_candidate(
                    &format!("{module}.{member}"),
                    loaded_by_name,
                    seen,
                    pending,
                );
            }
        }
    }
}

fn scan_import_references(
    units: &[LoadedModule],
    root: &Path,
    loaded_by_name: &HashMap<&str, usize>,
) -> ImportReferences {
    let mut refs = ImportReferences::default();
    let search_roots = crate::module_search_roots(root, root);
    let stdlib_root =
        crate::bundled_stdlib_root().map(|path| fs::canonicalize(&path).unwrap_or(path));
    let project_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut pending: Vec<String> = Vec::new();
    let mut seen_paths: HashSet<std::path::PathBuf> = HashSet::new();

    for unit in units {
        let mut raw = Vec::new();
        collect_all_imports(&unit.module.body, &unit.name, &unit.package, &mut raw);
        absorb_raw_imports(
            &raw,
            &mut refs,
            loaded_by_name,
            &mut seen_names,
            &mut pending,
        );
    }

    let mut cursor = 0usize;
    while cursor < pending.len() {
        let name = pending[cursor].clone();
        cursor += 1;
        let Some(chain) = crate::resolve_module(&search_roots, &name) else {
            continue;
        };
        for resolved in chain {
            if resolved.namespace || loaded_by_name.contains_key(resolved.name.as_str()) {
                continue;
            }
            let path = fs::canonicalize(&resolved.path).unwrap_or_else(|_| resolved.path.clone());
            let allowed = path.starts_with(&project_root)
                || stdlib_root
                    .as_ref()
                    .is_some_and(|stdlib| path.starts_with(stdlib));
            if !allowed || !seen_paths.insert(path.clone()) {
                continue;
            }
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
            let mut raw = Vec::new();
            collect_all_imports(&module.body, &resolved.name, &resolved.package, &mut raw);
            absorb_raw_imports(
                &raw,
                &mut refs,
                loaded_by_name,
                &mut seen_names,
                &mut pending,
            );
        }
    }
    refs
}

fn record_import_target(name: &str, loaded_by_name: &HashMap<&str, usize>, out: &mut Vec<usize>) {
    let mut prefix = String::new();
    for part in name.split('.').filter(|part| !part.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('.');
        }
        prefix.push_str(part);
        if let Some(&index) = loaded_by_name.get(prefix.as_str()) {
            push_unique(out, index);
        }
    }
}

fn collect_nested_imports(
    unit: &LoadedModule,
    is_entry: bool,
    loaded_by_name: &HashMap<&str, usize>,
) -> HashMap<String, Vec<usize>> {
    fn walk(
        body: &[ast::Stmt],
        unit: &LoadedModule,
        is_entry: bool,
        loaded_by_name: &HashMap<&str, usize>,
        scope: &mut Vec<String>,
        current: &mut Option<String>,
        out: &mut HashMap<String, Vec<usize>>,
    ) {
        let visit_child = |body: &[ast::Stmt],
                           scope: &mut Vec<String>,
                           current: &mut Option<String>,
                           out: &mut HashMap<String, Vec<usize>>| {
            walk(body, unit, is_entry, loaded_by_name, scope, current, out);
        };
        for statement in body {
            match statement {
                ast::Stmt::Import(import) => {
                    if let Some(function) = current.as_ref() {
                        for alias in &import.names {
                            let targets = out.entry(function.clone()).or_default();
                            record_import_target(alias.name.as_str(), loaded_by_name, targets);
                        }
                    }
                }
                ast::Stmt::ImportFrom(import) => {
                    if let Some(function) = current.as_ref() {
                        let level = import.level.map(|level| level.to_usize()).unwrap_or(0);
                        let module = resolve_import_module(
                            unit,
                            import
                                .module
                                .as_ref()
                                .map(ToString::to_string)
                                .as_deref()
                                .unwrap_or(""),
                            level,
                        );
                        let targets = out.entry(function.clone()).or_default();
                        if !module.is_empty() {
                            record_import_target(&module, loaded_by_name, targets);
                        }
                        for alias in &import.names {
                            let name = alias.name.to_string();
                            if name != "*" && !module.is_empty() {
                                record_import_target(
                                    &format!("{module}.{name}"),
                                    loaded_by_name,
                                    targets,
                                );
                            }
                        }
                    }
                }
                ast::Stmt::FunctionDef(function) => {
                    scope.push(function.name.to_string());
                    let previous = current.clone();
                    let qualname = scope.join(".");
                    *current = Some(if is_entry {
                        qualname
                    } else {
                        format!("{}.{}", unit.name, qualname)
                    });
                    walk(
                        &function.body,
                        unit,
                        is_entry,
                        loaded_by_name,
                        scope,
                        current,
                        out,
                    );
                    *current = previous;
                    scope.pop();
                }
                ast::Stmt::AsyncFunctionDef(function) => {
                    scope.push(function.name.to_string());
                    let previous = current.clone();
                    let qualname = scope.join(".");
                    *current = Some(if is_entry {
                        qualname
                    } else {
                        format!("{}.{}", unit.name, qualname)
                    });
                    walk(
                        &function.body,
                        unit,
                        is_entry,
                        loaded_by_name,
                        scope,
                        current,
                        out,
                    );
                    *current = previous;
                    scope.pop();
                }
                ast::Stmt::ClassDef(class) => {
                    scope.push(class.name.to_string());
                    walk(
                        &class.body,
                        unit,
                        is_entry,
                        loaded_by_name,
                        scope,
                        current,
                        out,
                    );
                    scope.pop();
                }
                ast::Stmt::If(statement) => {
                    visit_child(&statement.body, scope, current, out);
                    visit_child(&statement.orelse, scope, current, out);
                }
                ast::Stmt::For(statement) => {
                    visit_child(&statement.body, scope, current, out);
                    visit_child(&statement.orelse, scope, current, out);
                }
                ast::Stmt::AsyncFor(statement) => {
                    visit_child(&statement.body, scope, current, out);
                    visit_child(&statement.orelse, scope, current, out);
                }
                ast::Stmt::While(statement) => {
                    visit_child(&statement.body, scope, current, out);
                    visit_child(&statement.orelse, scope, current, out);
                }
                ast::Stmt::With(statement) => {
                    visit_child(&statement.body, scope, current, out);
                }
                ast::Stmt::AsyncWith(statement) => {
                    visit_child(&statement.body, scope, current, out);
                }
                ast::Stmt::Match(statement) => {
                    for case in &statement.cases {
                        visit_child(&case.body, scope, current, out);
                    }
                }
                ast::Stmt::Try(statement) => {
                    visit_child(&statement.body, scope, current, out);
                    for handler in &statement.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        visit_child(&handler.body, scope, current, out);
                    }
                    visit_child(&statement.orelse, scope, current, out);
                    visit_child(&statement.finalbody, scope, current, out);
                }
                ast::Stmt::TryStar(statement) => {
                    visit_child(&statement.body, scope, current, out);
                    for handler in &statement.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        visit_child(&handler.body, scope, current, out);
                    }
                    visit_child(&statement.orelse, scope, current, out);
                    visit_child(&statement.finalbody, scope, current, out);
                }
                _ => {}
            }
        }
    }
    let mut out = HashMap::new();
    let mut scope = Vec::new();
    let mut current = None;
    walk(
        &unit.module.body,
        unit,
        is_entry,
        loaded_by_name,
        &mut scope,
        &mut current,
        &mut out,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn mark_unit_needed(
    unit_index: usize,
    hard_deps: &[Vec<usize>],
    _unit_names: &[String],
    unit_initializers: &[Vec<FunctionId>],
    unit_extra_roots: &[Vec<(FunctionId, &'static str)>],
    unit_needed: &mut [bool],
    kept: &mut [bool],
    reasons: &mut [Option<String>],
    queue: &mut Vec<FunctionId>,
) {
    let mut stack = vec![unit_index];
    while let Some(unit) = stack.pop() {
        if unit >= unit_needed.len() || unit_needed[unit] {
            continue;
        }
        unit_needed[unit] = true;
        for &initializer in &unit_initializers[unit] {
            enqueue(initializer, "module initializer", kept, reasons, queue);
        }
        for &(id, reason) in &unit_extra_roots[unit] {
            enqueue(id, reason, kept, reasons, queue);
        }
        for &dependency in &hard_deps[unit] {
            if dependency < unit_needed.len() && !unit_needed[dependency] {
                stack.push(dependency);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn keep_module_namespace(
    module_key: &str,
    units: &[LoadedModule],
    unit_module_keys: &[String],
    unit_top_level: &[HashMap<String, FunctionId>],
    global_targets: &HashMap<(String, String), Vec<FunctionId>>,
    class_methods: &HashMap<(String, String), Vec<FunctionId>>,
    meta: &[FunctionMeta],
    kept: &mut [bool],
    reasons: &mut [Option<String>],
    queue: &mut Vec<FunctionId>,
    reachable_classes: &mut HashSet<(String, String)>,
) {
    let unit_index = unit_module_keys
        .iter()
        .position(|key| key == module_key)
        .or_else(|| match_loaded_unit(module_key, units));
    let Some(unit_index) = unit_index else {
        return;
    };
    let module_key = &unit_module_keys[unit_index];
    let mut ids: Vec<FunctionId> = unit_top_level[unit_index].values().copied().collect();
    for ((module, _), targets) in global_targets {
        if module == module_key {
            ids.extend(targets.iter().copied());
        }
    }
    ids.sort_unstable();
    ids.dedup();
    for id in ids {
        enqueue(id, "dynamic access keeps module", kept, reasons, queue);
    }
    let class_keys: Vec<(String, String)> = class_methods
        .keys()
        .filter(|(module, _)| module == module_key)
        .cloned()
        .collect();
    for key in class_keys {
        if reachable_classes.insert(key.clone()) {
            if let Some(methods) = class_methods.get(&key) {
                for &method in methods {
                    let reason = if meta[method as usize]
                        .name
                        .rsplit('.')
                        .next()
                        .is_some_and(is_dunder_function)
                    {
                        "dunder"
                    } else {
                        "reachable"
                    };
                    enqueue(method, reason, kept, reasons, queue);
                }
            }
        }
    }
}

fn enqueue(
    id: FunctionId,
    reason: &str,
    kept: &mut [bool],
    reasons: &mut [Option<String>],
    queue: &mut Vec<FunctionId>,
) {
    let index = id as usize;
    if index >= kept.len() {
        return;
    }
    if kept[index] {
        if matches!(reason, "decorator" | "__all__" | "dunder")
            && matches!(
                reasons[index].as_deref(),
                Some("reachable") | Some("address reference")
            )
        {
            reasons[index] = Some(reason.to_string());
        }
        return;
    }
    kept[index] = true;
    reasons[index] = Some(reason.to_string());
    queue.push(id);
}

#[derive(Default)]
struct DynamicEffects {
    module_attr_uses: Vec<(String, String)>,
    namespace_modules: BTreeSet<String>,
    project_fallback: bool,
}

fn str_const(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Const(hydro_ir::Const::Str(value)) => Some(value.as_str()),
        _ => None,
    }
}

fn keyword<'a>(keywords: &'a [(String, Expr)], name: &str) -> Option<&'a Expr> {
    keywords
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

fn import_call_target(expr: &Expr) -> Option<Option<String>> {
    match &expr.kind {
        ExprKind::Call {
            callee: Callee::Builtin(Builtin::Import),
            args,
        } => Some(args.first().and_then(str_const).map(str::to_string)),
        ExprKind::CallKw {
            callee,
            args,
            keywords,
        } => {
            if matches!(&callee.kind, ExprKind::BuiltinRef(Builtin::Import)) {
                let argument = args.first().or_else(|| keyword(keywords, "name"));
                return Some(argument.and_then(str_const).map(str::to_string));
            }
            None
        }
        ExprKind::ModuleCall {
            module,
            function,
            args,
            keywords,
        } if (module == "importlib" && function == "import_module")
            || (module == "builtins" && function == "__import__") =>
        {
            let argument = args.first().or_else(|| keyword(keywords, "name"));
            Some(argument.and_then(str_const).map(str::to_string))
        }
        _ => None,
    }
}

fn resolve_module_expr(expr: &Expr, aliases: &HashMap<LocalId, String>) -> Option<String> {
    match &expr.kind {
        ExprKind::ModuleRef { module } | ExprKind::ExtensionModuleRef { module, .. } => {
            Some(module.clone())
        }
        ExprKind::Local(id) => aliases.get(id).cloned(),
        _ => import_call_target(expr).flatten(),
    }
}

fn collect_alias_sources<'a>(body: &'a [Stmt], out: &mut Vec<(LocalId, &'a Expr)>) {
    fn walk<'a>(body: &'a [Stmt], out: &mut Vec<(LocalId, &'a Expr)>) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::Assign { target, value } => out.push((*target, value)),
                StmtKind::CellAssign { target, value } => out.push((*target, value)),
                StmtKind::CellInit {
                    target,
                    value: Some(value),
                } => out.push((*target, value)),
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

fn builtin_from_name(name: &str) -> Option<Builtin> {
    Some(match name {
        "getattr" => Builtin::Getattr,
        "hasattr" => Builtin::Hasattr,
        "globals" => Builtin::Globals,
        "locals" => Builtin::Locals,
        "vars" => Builtin::Vars,
        "eval" => Builtin::Eval,
        "exec" => Builtin::Exec,
        "__import__" => Builtin::Import,
        _ => return None,
    })
}

struct DynamicAnalyzer<'a> {
    aliases: HashMap<LocalId, String>,
    own_module: &'a str,
    is_module_body: bool,
    is_project: bool,
    unit_index: usize,
    units: &'a [LoadedModule],
    unit_module_keys: &'a [String],
    effects: DynamicEffects,
}

impl<'a> DynamicAnalyzer<'a> {
    fn new(
        function: &'a Function,
        own_module: &'a str,
        is_module_body: bool,
        is_project: bool,
        unit_index: usize,
        units: &'a [LoadedModule],
        unit_module_keys: &'a [String],
    ) -> DynamicAnalyzer<'a> {
        let mut sources = Vec::new();
        collect_alias_sources(&function.body, &mut sources);
        let mut aliases = HashMap::new();
        loop {
            let mut changed = false;
            for (target, value) in &sources {
                if let Some(module) = resolve_module_expr(value, &aliases) {
                    if aliases.get(target) != Some(&module) {
                        aliases.insert(*target, module);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let _ = function;
        DynamicAnalyzer {
            aliases,
            own_module,
            is_module_body,
            is_project,
            unit_index,
            units,
            unit_module_keys,
            effects: DynamicEffects::default(),
        }
    }

    fn fallback_unresolved(&mut self, receiver: Option<&Expr>) {
        // Only project modules get the bounded whole-project fallback: a
        // stdlib computed attribute access such as `getattr(self, name)` on an
        // instance addresses that object's class (whose methods stay with a
        // reachable class), not the module's other functions.
        let _ = receiver;
        if self.is_project {
            self.effects.project_fallback = true;
        }
    }

    fn add_computed_import(&mut self) {
        self.effects
            .namespace_modules
            .insert(self.own_module.to_string());
        if self.is_project {
            self.effects.project_fallback = true;
        } else {
            for &dep in &self.units[self.unit_index].deps {
                self.effects
                    .namespace_modules
                    .insert(self.unit_module_keys[dep].clone());
            }
        }
    }

    fn visit_dynamic_builtin(
        &mut self,
        builtin: Builtin,
        args: &[Expr],
        keywords: &[(String, Expr)],
        has_star: bool,
    ) {
        let mut skip_receiver = false;
        match builtin {
            Builtin::Getattr | Builtin::Hasattr => {
                let receiver = args.first();
                let name_expr = args.get(1).or_else(|| keyword(keywords, "name"));
                let literal = name_expr.and_then(str_const).map(str::to_string);
                if has_star {
                    self.fallback_unresolved(receiver);
                } else if let Some(receiver) = receiver {
                    if let Some(module) = resolve_module_expr(receiver, &self.aliases) {
                        skip_receiver = true;
                        match literal {
                            Some(name)
                                if matches!(builtin, Builtin::Getattr | Builtin::Hasattr) =>
                            {
                                self.effects.module_attr_uses.push((module, name));
                            }
                            _ => {
                                self.effects.namespace_modules.insert(module);
                            }
                        }
                    } else if literal.is_none() {
                        self.fallback_unresolved(Some(receiver));
                    }
                } else {
                    self.fallback_unresolved(None);
                }
            }
            Builtin::Globals => {
                self.effects
                    .namespace_modules
                    .insert(self.own_module.to_string());
            }
            Builtin::Locals => {
                if self.is_module_body {
                    self.effects
                        .namespace_modules
                        .insert(self.own_module.to_string());
                }
            }
            Builtin::Vars => {
                if let Some(receiver) = args.first() {
                    if let Some(module) = resolve_module_expr(receiver, &self.aliases) {
                        skip_receiver = true;
                        self.effects.namespace_modules.insert(module);
                    } else {
                        self.fallback_unresolved(Some(receiver));
                    }
                } else if self.is_module_body {
                    self.effects
                        .namespace_modules
                        .insert(self.own_module.to_string());
                }
            }
            Builtin::Eval | Builtin::Exec => {
                self.effects
                    .namespace_modules
                    .insert(self.own_module.to_string());
            }
            Builtin::Import => {
                let target = if has_star {
                    None
                } else {
                    args.first()
                        .or_else(|| keyword(keywords, "name"))
                        .and_then(str_const)
                        .map(str::to_string)
                };
                match target {
                    Some(module) => {
                        self.effects.namespace_modules.insert(module);
                    }
                    None => self.add_computed_import(),
                }
            }
            _ => {}
        }
        for (index, arg) in args.iter().enumerate() {
            if skip_receiver && index == 0 {
                continue;
            }
            self.visit_expr(arg);
        }
        for (_, value) in keywords {
            self.visit_expr(value);
        }
    }

    fn visit_setattr_builtin(
        &mut self,
        args: &[Expr],
        keywords: &[(String, Expr)],
        has_star: bool,
    ) {
        let receiver = args.first();
        let name_expr = args.get(1).or_else(|| keyword(keywords, "name"));
        let literal = name_expr.and_then(str_const).map(str::to_string);
        let mut skip_receiver = false;
        if has_star {
            self.fallback_unresolved(receiver);
        } else if let Some(receiver) = receiver {
            if let Some(module) = resolve_module_expr(receiver, &self.aliases) {
                skip_receiver = true;
                let _ = literal;
                self.effects.namespace_modules.insert(module);
            } else {
                self.fallback_unresolved(Some(receiver));
            }
        } else {
            self.fallback_unresolved(None);
        }
        for (index, arg) in args.iter().enumerate() {
            if skip_receiver && index == 0 {
                continue;
            }
            self.visit_expr(arg);
        }
        for (_, value) in keywords {
            self.visit_expr(value);
        }
    }

    fn is_globals_call(expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Call {
                callee: Callee::Builtin(Builtin::Globals),
                ..
            } => true,
            ExprKind::CallKw { callee, .. } => {
                matches!(&callee.kind, ExprKind::BuiltinRef(Builtin::Globals))
            }
            ExprKind::CallFull { callee, .. } => {
                matches!(&callee.kind, ExprKind::BuiltinRef(Builtin::Globals))
            }
            _ => false,
        }
    }

    fn visit_builtin_call(
        &mut self,
        builtin: Builtin,
        args: &[Expr],
        keywords: &[(String, Expr)],
        has_star: bool,
    ) {
        if matches!(
            builtin,
            Builtin::Getattr
                | Builtin::Hasattr
                | Builtin::Globals
                | Builtin::Locals
                | Builtin::Vars
                | Builtin::Eval
                | Builtin::Exec
                | Builtin::Import
        ) {
            self.visit_dynamic_builtin(builtin, args, keywords, has_star);
        } else {
            for arg in args {
                self.visit_expr(arg);
            }
            for (_, value) in keywords {
                self.visit_expr(value);
            }
        }
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expr(expr) => self.visit_expr(expr),
            StmtKind::Assign { target, value } => {
                if self.aliases.contains_key(target)
                    && resolve_module_expr(value, &self.aliases).is_some()
                {
                    // Alias initialization; its uses are followed precisely.
                } else {
                    self.visit_expr(value);
                }
            }
            StmtKind::CellAssign { target, value } => {
                if self.aliases.contains_key(target)
                    && resolve_module_expr(value, &self.aliases).is_some()
                {
                } else {
                    self.visit_expr(value);
                }
            }
            StmtKind::CellInit { value, .. } => {
                if let Some(value) = value {
                    self.visit_expr(value);
                }
            }
            StmtKind::GlobalSet { value, .. } => {
                if resolve_module_expr(value, &self.aliases).is_none() {
                    self.visit_expr(value);
                }
            }
            StmtKind::AugAssign { value, .. } => self.visit_expr(value),
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                self.visit_expr(cond);
                for statement in then_body.iter().chain(else_body) {
                    self.visit_stmt(statement);
                }
            }
            StmtKind::While {
                cond,
                body,
                else_body,
            } => {
                self.visit_expr(cond);
                for statement in body.iter().chain(else_body) {
                    self.visit_stmt(statement);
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
                self.visit_expr(start);
                self.visit_expr(stop);
                if let Some(step) = step {
                    self.visit_expr(step);
                }
                for statement in body.iter().chain(else_body) {
                    self.visit_stmt(statement);
                }
            }
            StmtKind::ForEach {
                iterable,
                body,
                else_body,
                ..
            } => {
                self.visit_expr(iterable);
                for statement in body.iter().chain(else_body) {
                    self.visit_stmt(statement);
                }
            }
            StmtKind::Unpack { targets, value } => {
                for target in targets {
                    self.visit_unpack_target(target);
                }
                self.visit_expr(value);
            }
            StmtKind::SetSubscript {
                object,
                index,
                value,
            } => {
                if !Self::is_globals_call(object) {
                    self.visit_expr(object);
                }
                self.visit_expr(index);
                self.visit_expr(value);
            }
            StmtKind::SetSlice {
                target,
                start,
                stop,
                step,
                value,
            } => {
                self.visit_expr(target);
                self.visit_expr(start);
                self.visit_expr(stop);
                self.visit_expr(step);
                self.visit_expr(value);
            }
            StmtKind::Closure { .. } => {}
            StmtKind::ClassDef {
                bases,
                metaclass,
                attributes,
                ..
            } => {
                for base in bases {
                    self.visit_expr(base);
                }
                if let Some(metaclass) = metaclass {
                    self.visit_expr(metaclass);
                }
                for attribute in attributes {
                    self.visit_expr(&attribute.value);
                }
            }
            StmtKind::SetAttr { object, value, .. } => {
                self.visit_expr(object);
                self.visit_expr(value);
            }
            StmtKind::Return(value) | StmtKind::Yield { value } => {
                if let Some(value) = value {
                    self.visit_expr(value);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Pass => {}
            StmtKind::Raise { msg, cause, .. } => {
                if let Some(msg) = msg {
                    self.visit_expr(msg);
                }
                if let Some(cause) = cause {
                    self.visit_expr(cause);
                }
            }
            StmtKind::Assert { test, msg } => {
                self.visit_expr(test);
                if let Some(msg) = msg {
                    self.visit_expr(msg);
                }
            }
            StmtKind::Delete { targets } => {
                for target in targets {
                    match target {
                        DeleteTarget::Attr { object, .. } => self.visit_expr(object),
                        DeleteTarget::Subscript { object, index } => {
                            self.visit_expr(object);
                            self.visit_expr(index);
                        }
                        DeleteTarget::Slice {
                            object,
                            start,
                            stop,
                            step,
                        } => {
                            self.visit_expr(object);
                            self.visit_expr(start);
                            self.visit_expr(stop);
                            self.visit_expr(step);
                        }
                        _ => {}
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
                for statement in body {
                    self.visit_stmt(statement);
                }
                for handler in handlers {
                    if let Some(exc_expr) = &handler.exc_expr {
                        self.visit_expr(exc_expr);
                    }
                    for statement in &handler.body {
                        self.visit_stmt(statement);
                    }
                }
                for statement in else_body.iter().chain(finally_body) {
                    self.visit_stmt(statement);
                }
            }
        }
    }

    fn visit_unpack_target(&mut self, target: &UnpackTarget) {
        match target {
            UnpackTarget::Star(inner) => self.visit_unpack_target(inner),
            UnpackTarget::Attr { object, .. } => self.visit_expr(object),
            UnpackTarget::Subscript { object, index } => {
                self.visit_expr(object);
                self.visit_expr(index);
            }
            UnpackTarget::Nested(targets) => {
                for target in targets {
                    self.visit_unpack_target(target);
                }
            }
            _ => {}
        }
    }

    fn visit_clauses(&mut self, clauses: &[CompClause]) {
        for clause in clauses {
            match &clause.target {
                CompTarget::Unpack(targets) => {
                    for target in targets {
                        self.visit_unpack_target(target);
                    }
                }
                CompTarget::Name(_) => {}
            }
            self.visit_expr(&clause.iterable);
            for condition in &clause.conditions {
                self.visit_expr(condition);
            }
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Const(hydro_ir::Const::Global { .. })
            | ExprKind::Const(_)
            | ExprKind::CellGet(_)
            | ExprKind::BuiltinRef(_)
            | ExprKind::ExceptionClass(_)
            | ExprKind::DeferredImport { .. }
            | ExprKind::ExtensionAttr { .. } => {}
            ExprKind::Local(id) => {
                if let Some(module) = self.aliases.get(id) {
                    self.effects.namespace_modules.insert(module.clone());
                }
            }
            ExprKind::ModuleRef { module } | ExprKind::ExtensionModuleRef { module, .. } => {
                self.effects.namespace_modules.insert(module.clone());
            }
            ExprKind::FunctionRef(_) | ExprKind::GlobalGet { .. } | ExprKind::ModuleAttr { .. } => {
            }
            ExprKind::CellSet { value, .. }
            | ExprKind::NamedExpr { value, .. }
            | ExprKind::GlobalSet { value, .. } => self.visit_expr(value),
            ExprKind::StrBuilderNew { init } => self.visit_expr(init),
            ExprKind::StrBuilderAppend { builder, value } => {
                self.visit_expr(builder);
                self.visit_expr(value);
            }
            ExprKind::StrBuilderFinish { builder } => self.visit_expr(builder),
            ExprKind::Bin { lhs, rhs, .. }
            | ExprKind::BoolOp { lhs, rhs, .. }
            | ExprKind::Subscript {
                object: lhs,
                index: rhs,
            } => {
                if let ExprKind::Subscript { object, index } = &expr.kind {
                    if Self::is_globals_call(object) {
                        if let Some(name) = str_const(index) {
                            self.effects
                                .module_attr_uses
                                .push((self.own_module.to_string(), name.to_string()));
                        } else {
                            self.visit_expr(object);
                        }
                        self.visit_expr(index);
                        return;
                    }
                }
                self.visit_expr(lhs);
                self.visit_expr(rhs);
            }
            ExprKind::Un { operand, .. } => self.visit_expr(operand),
            ExprKind::IfExp { test, then, orelse } => {
                self.visit_expr(test);
                self.visit_expr(then);
                self.visit_expr(orelse);
            }
            ExprKind::List(items) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
                for item in items {
                    self.visit_expr(item);
                }
            }
            ExprKind::Dict(pairs) => {
                for (key, value) in pairs {
                    self.visit_expr(key);
                    self.visit_expr(value);
                }
            }
            ExprKind::Slice {
                object,
                start,
                stop,
                step,
            } => {
                self.visit_expr(object);
                if let Some(start) = start {
                    self.visit_expr(start);
                }
                if let Some(stop) = stop {
                    self.visit_expr(stop);
                }
                if let Some(step) = step {
                    self.visit_expr(step);
                }
            }
            ExprKind::ModuleCall {
                module,
                function,
                args,
                keywords,
            } => {
                let builtin = if module == "builtins" {
                    builtin_from_name(function)
                } else {
                    None
                };
                if module == "importlib" && function == "import_module" {
                    self.visit_builtin_call(Builtin::Import, args, keywords, false);
                } else if module == "builtins" && matches!(function.as_str(), "setattr" | "delattr")
                {
                    self.visit_setattr_builtin(args, keywords, false);
                } else if let Some(builtin) = builtin {
                    self.visit_builtin_call(builtin, args, keywords, false);
                } else {
                    for arg in args {
                        self.visit_expr(arg);
                    }
                    for (_, value) in keywords {
                        self.visit_expr(value);
                    }
                }
            }
            ExprKind::GetAttr { object, name } => {
                if let Some(module) = resolve_module_expr(object, &self.aliases) {
                    self.effects
                        .module_attr_uses
                        .push((module, name.to_string()));
                } else {
                    self.visit_expr(object);
                }
            }
            ExprKind::IndirectCall { callee, args, star } => {
                self.visit_expr(callee);
                for arg in args {
                    self.visit_expr(arg);
                }
                if let Some(star) = star {
                    self.visit_expr(star);
                }
            }
            ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
                self.visit_expr(element);
                self.visit_clauses(clauses);
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                self.visit_expr(key);
                self.visit_expr(value);
                self.visit_clauses(clauses);
            }
            ExprKind::MethodCall {
                object,
                method,
                args,
                star,
                keywords,
                double_star,
            } => {
                if let Some(module) = resolve_module_expr(object, &self.aliases) {
                    self.effects
                        .module_attr_uses
                        .push((module, method.to_string()));
                } else {
                    self.visit_expr(object);
                }
                for arg in args {
                    self.visit_expr(arg);
                }
                if let Some(star) = star {
                    self.visit_expr(star);
                }
                for (_, value) in keywords {
                    self.visit_expr(value);
                }
                if let Some(double_star) = double_star {
                    self.visit_expr(double_star);
                }
            }
            ExprKind::Call { callee, args } => {
                if let Callee::Builtin(builtin) = callee {
                    self.visit_builtin_call(*builtin, args, &[], false);
                } else {
                    for arg in args {
                        self.visit_expr(arg);
                    }
                }
            }
            ExprKind::CallKw {
                callee,
                args,
                keywords,
            } => {
                if let ExprKind::BuiltinRef(builtin) = &callee.kind {
                    self.visit_builtin_call(*builtin, args, keywords, false);
                } else {
                    self.visit_expr(callee);
                    for arg in args {
                        self.visit_expr(arg);
                    }
                    for (_, value) in keywords {
                        self.visit_expr(value);
                    }
                }
            }
            ExprKind::CallFull {
                callee,
                args,
                star,
                keywords,
                double_star,
            } => {
                if let ExprKind::BuiltinRef(builtin) = &callee.kind {
                    if matches!(builtin, Builtin::Import) {
                        self.add_computed_import();
                    }
                    self.visit_builtin_call(*builtin, args, keywords, star.is_some());
                } else {
                    self.visit_expr(callee);
                    for arg in args {
                        self.visit_expr(arg);
                    }
                    if let Some(star) = star {
                        self.visit_expr(star);
                    }
                    for (_, value) in keywords {
                        self.visit_expr(value);
                    }
                }
                if let Some(double_star) = double_star {
                    self.visit_expr(double_star);
                }
            }
            ExprKind::ClassCall {
                class,
                args,
                dynamic_kwargs,
                ..
            } => {
                self.visit_expr(class);
                for arg in args {
                    self.visit_expr(arg);
                }
                if let Some(dynamic_kwargs) = dynamic_kwargs {
                    self.visit_expr(dynamic_kwargs);
                }
            }
            ExprKind::DeferredCall { callee, args } => {
                if let Some(callee) = callee {
                    self.visit_expr(callee);
                }
                for arg in args {
                    self.visit_expr(arg);
                }
            }
            ExprKind::Await { value } | ExprKind::YieldFrom { value } => self.visit_expr(value),
            ExprKind::Yield { value } => {
                if let Some(value) = value {
                    self.visit_expr(value);
                }
            }
            ExprKind::Template { interpolations, .. } => {
                for interpolation in interpolations {
                    self.visit_expr(&interpolation.value);
                    if let Some(format_spec) = &interpolation.format_spec {
                        self.visit_expr(format_spec);
                    }
                }
            }
        }
    }
}

fn analyze_dynamic_effects(
    function: &Function,
    function_name: &str,
    unit_index: usize,
    is_module_body: bool,
    units: &[LoadedModule],
    unit_module_keys: &[String],
    is_project_unit: &[bool],
) -> DynamicEffects {
    let _ = function_name;
    let own_module = &unit_module_keys[unit_index];
    let mut analyzer = DynamicAnalyzer::new(
        function,
        own_module,
        is_module_body,
        is_project_unit[unit_index],
        unit_index,
        units,
        unit_module_keys,
    );
    for param in &function.params {
        if let Some(default_expr) = &param.default_expr {
            analyzer.visit_expr(default_expr);
        }
    }
    for stmt in &function.body {
        analyzer.visit_stmt(stmt);
    }
    analyzer.effects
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
    fn visit_stmt(&mut self, node: ast::Stmt) {
        if let ast::Stmt::Assign(assign) = &node {
            if assign.targets.iter().any(
                |target| matches!(target, ast::Expr::Name(name) if name.id.as_str() == "__all__"),
            ) {
                return;
            }
        }
        if let ast::Stmt::AugAssign(assign) = &node {
            if matches!(&*assign.target, ast::Expr::Name(name) if name.id.as_str() == "__all__") {
                return;
            }
        }
        self.generic_visit_stmt(node);
    }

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
            match &value.kind {
                ExprKind::FunctionRef(id) => skip.top_level.get(name) == Some(id),
                ExprKind::Local(local) => skip.class_targets.contains(local),
                _ => false,
            }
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
        walk_stmt(stmt, mirror, module_body, sink);
    }
}

fn walk_stmt<'a>(
    stmt: &'a Stmt,
    mirror: Option<&MirrorSkip<'a>>,
    module_body: bool,
    sink: &mut impl FnMut(Use<'a>),
) {
    if let Some(skip) = mirror {
        if is_mirror_statement(stmt, skip) {
            return;
        }
    }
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
                walk_stmt(statement, mirror, module_body, sink);
            }
        }
        StmtKind::While {
            cond,
            body,
            else_body,
        } => {
            walk_expr(cond, sink);
            for statement in body.iter().chain(else_body.iter()) {
                walk_stmt(statement, mirror, module_body, sink);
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
                walk_stmt(statement, mirror, module_body, sink);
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
                walk_stmt(statement, mirror, module_body, sink);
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
            walk_stmts_all(
                body,
                mirror,
                handlers,
                else_body,
                finally_body,
                module_body,
                sink,
            );
        }
    }
}

fn walk_stmts_all<'a>(
    body: &'a [Stmt],
    mirror: Option<&MirrorSkip<'a>>,
    handlers: &'a [Handler],
    else_body: &'a [Stmt],
    finally_body: &'a [Stmt],
    module_body: bool,
    sink: &mut impl FnMut(Use<'a>),
) {
    for statement in body {
        walk_stmt(statement, mirror, module_body, sink);
    }
    for handler in handlers {
        if let Some(exc_expr) = &handler.exc_expr {
            walk_expr(exc_expr, sink);
        }
        for statement in &handler.body {
            walk_stmt(statement, mirror, module_body, sink);
        }
    }
    for statement in else_body.iter().chain(finally_body.iter()) {
        walk_stmt(statement, mirror, module_body, sink);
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
        ExprKind::Local(id) => sink(Use::Local(*id)),
        ExprKind::Const(_)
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
