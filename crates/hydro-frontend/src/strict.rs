//! Strict typing: the three typing modes, annotation suggestions, and the
//! compile-time diagnostics that enforce written-out types.
//!
//! Hydro keeps its normal gradual checker (`sema`) for CPython semantics. This
//! module is the opt-in strict layer described in `docs/STRICT_TYPING.md`:
//!
//! * [`TypeMode`] selects `none` (today's gradual behaviour), `strict`
//!   (annotations are written out; the default for a project compile) or
//!   `implied` (API boundaries are annotated, locals and private helpers are
//!   inferred).
//! * [`suggest_annotations`] infers the annotation a missing binding should
//!   carry and reports it as a machine-applicable [`Suggestion`]; the toolchain
//!   (`tea lint`) renders those in cargo style.
//! * [`apply_suggestions`] rewrites the source with only the suggested text
//!   inserted or replaced, preserving comments, formatting, CRLF line endings
//!   and UTF-8 exactly. Annotation suggestions use the `: <type>` form;
//!   convention suggestions carry a verbatim replacement.
//! * [`analyze`] produces the `HYD03xx` diagnostics (missing annotation, wrong
//!   argument type, return mismatch, wrong element type, ...).
//!
//! The analysis is intentionally a separate pass over the parser AST. It never
//! changes the IR or the runtime semantics: a program that compiles under
//! `strict` emits the same code as the same program under `none`, only with the
//! types the author wrote available to the optimizer.

use std::collections::{HashMap, HashSet};

use hydro_ir::SemanticsMode;
use rustpython_parser::ast::{self, Ranged};
use rustpython_parser::text_size::TextRange;

use crate::diag::{line_col, Diagnostic};

/// Strict-typing diagnostics. The block is distinct from the gradual
/// `HYD0100`/`HYD0102` codes so a tool can tell a written-type violation from a
/// runtime-semantics one.
pub mod strict_codes {
    /// A binding that strict mode requires to be annotated has no annotation.
    pub const MISSING: &str = "HYD0301";
    /// A call argument's literal type does not match the declared parameter.
    pub const ARGUMENT: &str = "HYD0302";
    /// A `return` value does not match the declared return type.
    pub const RETURN: &str = "HYD0303";
    /// An element of a parameterized container has the wrong type.
    pub const ELEMENT: &str = "HYD0304";
    /// An `Optional`/union is used without a `None` check (narrowing failure).
    pub const OPTIONAL: &str = "HYD0305";
    /// An assignment stores a value of the wrong type in a typed binding.
    pub const ASSIGN: &str = "HYD0306";
    /// A parameterized type argument count is wrong (`list[int, str]`).
    pub const TYPE_ARITY: &str = "HYD0307";
}

/// How strictly a compilation enforces written types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TypeMode {
    /// Gradual: annotations are respected where present, everything else is
    /// `Any`, and CPython semantics are preserved exactly.
    None,
    /// Types are written out explicitly at every binding. The compiler still
    /// infers internally to suggest annotations, never to silently accept a
    /// missing one.
    #[default]
    Strict,
    /// Kotlin style: public signatures are explicit, locals and private
    /// helpers are inferred. Same static checks, same typed codegen.
    Implied,
}

impl TypeMode {
    /// Parse the spelling used by `--types=...`, the project config and the
    /// `# hydro: types=...` pragma.
    pub fn parse(value: &str) -> Option<TypeMode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "0" | "gradual" => Some(TypeMode::None),
            "strict" | "on" | "1" => Some(TypeMode::Strict),
            "implied" | "infer" | "2" => Some(TypeMode::Implied),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            TypeMode::None => "none",
            TypeMode::Strict => "strict",
            TypeMode::Implied => "implied",
        }
    }
}

/// Per-compilation options. Extend additively; the toolchain maps CLI flags and
/// project configuration onto this.
#[derive(Clone, Debug)]
pub struct CompileOptions {
    /// Typing mode. Defaults to [`TypeMode::Strict`].
    pub types: TypeMode,
    /// Semantics mode. Defaults to [`SemanticsMode::PythonCompatible`]; the
    /// layer checker only runs for [`SemanticsMode::HydroNative`].
    pub semantics: SemanticsMode,
    /// Opt-in runtime execution graph (HS3). When false (the default) no
    /// tracing code is generated at all; when true every `run` call is wrapped
    /// so `hydro-runtime` can append start/end records to
    /// `.hydro/graphs/execution.ndjson`.
    pub graph: bool,
    /// Graph-based dead-code pruning (HS5), default `true`. It only applies in
    /// [`SemanticsMode::HydroNative`]; the default
    /// [`SemanticsMode::PythonCompatible`] pipeline ignores it completely.
    pub prune: bool,
}

impl Default for CompileOptions {
    fn default() -> Self {
        CompileOptions {
            types: TypeMode::default(),
            semantics: SemanticsMode::default(),
            graph: false,
            prune: true,
        }
    }
}

impl CompileOptions {
    pub fn with_types(types: TypeMode) -> CompileOptions {
        CompileOptions {
            types,
            ..CompileOptions::default()
        }
    }

    /// Turns on Hydro's project semantics for this compilation.
    pub fn with_semantics(mut self, semantics: SemanticsMode) -> CompileOptions {
        self.semantics = semantics;
        self
    }

    /// Turns on the opt-in runtime execution graph.
    pub fn with_graph(mut self, graph: bool) -> CompileOptions {
        self.graph = graph;
        self
    }

    /// Enables or disables graph-based dead-code pruning (HS5).
    ///
    /// `false` disables the pass; `true` keeps the default. It only has an
    /// effect in [`SemanticsMode::HydroNative`].
    pub fn prune(mut self, prune: bool) -> CompileOptions {
        self.prune = prune;
        self
    }
}

/// The mode requested by a `# hydro: types=...` module pragma.
///
/// The pragma is read from the leading comment block (the first ten lines), so
/// a shebang or encoding cookie may precede it. A module pragma overrides the
/// project configuration; it never turns off a *higher* level request, because
/// the caller decides precedence.
pub fn mode_pragma(source: &str) -> Option<TypeMode> {
    for line in source.lines().take(10) {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('#') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix("hydro:") else {
            continue;
        };
        for part in rest.split(',') {
            let part = part.trim();
            if let Some(value) = part.strip_prefix("types") {
                let value = value.trim_start().strip_prefix('=')?.trim();
                if let Some(mode) = TypeMode::parse(value) {
                    return Some(mode);
                }
            }
        }
    }
    None
}

/// A parsed annotation such as `int`, `list[str]`, `dict[str, int]`,
/// `tuple[int, ...]`, `Optional[str]` or `int | None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnnType {
    Int,
    Float,
    Complex,
    Bool,
    Str,
    Bytes,
    NoneType,
    Any,
    Never,
    List(Option<Box<AnnType>>),
    Dict(Option<Box<AnnType>>, Option<Box<AnnType>>),
    Set(Option<Box<AnnType>>),
    Tuple(Vec<AnnType>),
    Optional(Box<AnnType>),
    Union(Vec<AnnType>),
    /// A nominal class or an unrecognised spelling; kept as written.
    Instance(String),
}

impl AnnType {
    /// Parse annotation source text. Unknown spellings become
    /// [`AnnType::Instance`] (never an error), so the checker degrades to
    /// "trust the annotation" instead of rejecting nightly syntax.
    pub fn parse(text: &str) -> AnnType {
        parse_ann(text.trim())
    }

    /// Render back to source text (`list[int]`, `int | None`, ...).
    pub fn render(&self) -> String {
        match self {
            AnnType::Int => "int".into(),
            AnnType::Float => "float".into(),
            AnnType::Complex => "complex".into(),
            AnnType::Bool => "bool".into(),
            AnnType::Str => "str".into(),
            AnnType::Bytes => "bytes".into(),
            AnnType::NoneType => "None".into(),
            AnnType::Any => "Any".into(),
            AnnType::Never => "Never".into(),
            AnnType::List(element) => match element {
                Some(element) => format!("list[{}]", element.render()),
                None => "list".into(),
            },
            AnnType::Dict(key, value) => match (key, value) {
                (Some(key), Some(value)) => format!("dict[{}, {}]", key.render(), value.render()),
                _ => "dict".into(),
            },
            AnnType::Set(element) => match element {
                Some(element) => format!("set[{}]", element.render()),
                None => "set".into(),
            },
            AnnType::Tuple(elements) => {
                if elements.is_empty() {
                    "tuple".into()
                } else {
                    let inner: Vec<String> = elements.iter().map(AnnType::render).collect();
                    format!("tuple[{}]", inner.join(", "))
                }
            }
            AnnType::Optional(inner) => format!("Optional[{}]", inner.render()),
            AnnType::Union(variants) => {
                let inner: Vec<String> = variants.iter().map(AnnType::render).collect();
                inner.join(" | ")
            }
            AnnType::Instance(name) => name.clone(),
        }
    }

    /// Whether a value of type `got` is acceptable where `self` is expected.
    ///
    /// `int` is acceptable where `float` is (PEP 484 numeric tower), `bool`
    /// where `int`/`float` is, and `Any`/`object` are compatible both ways.
    pub fn accepts(&self, got: &AnnType) -> bool {
        if matches!(got, AnnType::Any | AnnType::Never) || matches!(self, AnnType::Any) {
            return true;
        }
        if got == self {
            return true;
        }
        match (self, got) {
            (AnnType::Float, AnnType::Int | AnnType::Bool) => true,
            (AnnType::Complex, AnnType::Int | AnnType::Float | AnnType::Bool) => true,
            (AnnType::Int, AnnType::Bool) => true,
            (AnnType::Optional(_), AnnType::NoneType) => true,
            (AnnType::Optional(inner), got) => inner.accepts(got),
            (AnnType::Union(variants), got) => variants.iter().any(|v| v.accepts(got)),
            // `object` is spelled as an instance named "object".
            (AnnType::Instance(name), _) if name == "object" => true,
            (AnnType::List(None), AnnType::List(_)) => true,
            (AnnType::List(Some(expected)), AnnType::List(Some(got))) => expected.accepts(got),
            (AnnType::Set(None), AnnType::Set(_)) => true,
            (AnnType::Set(Some(expected)), AnnType::Set(Some(got))) => expected.accepts(got),
            (AnnType::Dict(None, None), AnnType::Dict(_, _)) => true,
            (AnnType::Dict(Some(ek), Some(ev)), AnnType::Dict(Some(gk), Some(gv))) => {
                ek.accepts(gk) && ev.accepts(gv)
            }
            (AnnType::Tuple(expected), AnnType::Tuple(got)) => {
                expected.len() == got.len()
                    && expected
                        .iter()
                        .zip(got)
                        .all(|(expected, got)| expected.accepts(got))
            }
            // A nominal instance accepts an annotation spelled the same way or a
            // subclass it cannot see; trust the author for unknown class names.
            (AnnType::Instance(a), AnnType::Instance(b)) => a == b,
            _ => false,
        }
    }
}

/// Split `a, b` at top-level commas (respecting nested brackets).
fn split_top_level(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth -= 1,
            _ if ch == separator && depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts
}

fn generic_inner<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(name)?;
    let rest = rest.trim_start();
    let inner = rest.strip_prefix('[')?;
    let inner = inner.strip_suffix(']')?;
    Some(inner.trim())
}

fn parse_ann(text: &str) -> AnnType {
    let text = text.trim();
    if text.is_empty() {
        return AnnType::Any;
    }
    // A top-level `|` union.
    let parts = split_top_level(text, '|');
    if parts.len() > 1 {
        let variants: Vec<AnnType> = parts.iter().map(|part| parse_ann(part)).collect();
        return collapse_union(variants);
    }
    if let Some(inner) = generic_inner(text, "Optional") {
        return AnnType::Optional(Box::new(parse_ann(inner)));
    }
    if let Some(inner) = generic_inner(text, "Union") {
        let variants: Vec<AnnType> = split_top_level(inner, ',')
            .iter()
            .map(|part| parse_ann(part))
            .collect();
        return collapse_union(variants);
    }
    if let Some(inner) = generic_inner(text, "list").or_else(|| generic_inner(text, "List")) {
        let element = if inner == "..." {
            None
        } else {
            Some(Box::new(parse_ann(inner)))
        };
        return AnnType::List(element);
    }
    if let Some(inner) = generic_inner(text, "dict").or_else(|| generic_inner(text, "Dict")) {
        let parts = split_top_level(inner, ',');
        return match parts.as_slice() {
            [key, value] if inner != "..." => AnnType::Dict(
                Some(Box::new(parse_ann(key))),
                Some(Box::new(parse_ann(value))),
            ),
            _ => AnnType::Dict(None, None),
        };
    }
    if let Some(inner) = generic_inner(text, "set").or_else(|| generic_inner(text, "Set")) {
        let element = if inner == "..." {
            None
        } else {
            Some(Box::new(parse_ann(inner)))
        };
        return AnnType::Set(element);
    }
    if let Some(inner) = generic_inner(text, "tuple").or_else(|| generic_inner(text, "Tuple")) {
        if inner == "..." || inner.is_empty() {
            return AnnType::Tuple(Vec::new());
        }
        let elements = split_top_level(inner, ',')
            .iter()
            .filter(|part| !part.is_empty() && **part != "...")
            .map(|part| parse_ann(part))
            .collect();
        return AnnType::Tuple(elements);
    }
    match text {
        "int" => AnnType::Int,
        "float" => AnnType::Float,
        "complex" => AnnType::Complex,
        "bool" => AnnType::Bool,
        "str" => AnnType::Str,
        "bytes" => AnnType::Bytes,
        "None" | "NoneType" => AnnType::NoneType,
        "Any" | "typing.Any" => AnnType::Any,
        "Never" | "NoReturn" | "typing.Never" | "typing.NoReturn" => AnnType::Never,
        _ => AnnType::Instance(text.rsplit('.').next().unwrap_or(text).to_string()),
    }
}

fn collapse_union(variants: Vec<AnnType>) -> AnnType {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut has_none = false;
    for variant in variants {
        match variant {
            AnnType::NoneType => has_none = true,
            AnnType::Union(nested) => {
                for inner in nested {
                    if inner == AnnType::NoneType {
                        has_none = true;
                    } else if seen.insert(inner.render()) {
                        out.push(inner);
                    }
                }
            }
            other => {
                if seen.insert(other.render()) {
                    out.push(other);
                }
            }
        }
    }
    if has_none {
        if out.len() == 1 {
            return AnnType::Optional(Box::new(out.remove(0)));
        }
        out.push(AnnType::NoneType);
    }
    match out.len() {
        0 => AnnType::NoneType,
        1 => out.remove(0),
        _ => AnnType::Union(out),
    }
}

/// One machine-applicable (or reported-only) annotation suggestion.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub line: u32,
    /// 1-based byte column of the marked span.
    pub col: u32,
    pub end_col: u32,
    /// Byte offsets `[start, end)` the suggestion applies to. For a missing
    /// annotation this is an empty insertion point; for a replacement it is the
    /// span of the old annotation text.
    pub start: usize,
    pub end: usize,
    /// Annotation text to insert/replace, e.g. `"list[int]"`.
    pub text: String,
    /// Full source replacement for `[start, end)`. When set, it is used
    /// verbatim instead of the annotation-only `: <text>` form. Convention
    /// suggestions use this to rename a symbol; annotation suggestions leave it
    /// `None`.
    pub replacement: Option<String>,
    /// File the suggestion applies to, for suggestions computed over a whole
    /// project (project-relative path). Annotation suggestions leave it `None`
    /// because they belong to the source they were computed from.
    pub file: Option<String>,
    /// 0.0 (no idea) .. 1.0 (all call sites agree).
    pub confidence: f32,
    /// Whether `apply_suggestions` may apply this automatically.
    pub applicable: bool,
    /// Human-readable justification, e.g. "all call sites pass `str`".
    pub reason: String,
    pub kind: SuggestionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionKind {
    Parameter,
    Return,
    Variable,
    Field,
    /// A project-convention rewrite such as a symbol rename.
    Convention,
}

/// Infer the types of missing annotations in `source`.
///
/// The result is ordered by source position. Every entry is a *suggestion*; the
/// caller decides whether to render it (`tea lint`) or apply it
/// ([`apply_suggestions`]). Ambiguous bindings are reported with
/// `applicable = false` and a reason naming the candidates.
pub fn suggest_annotations(source: &str, filename: &str) -> Vec<Suggestion> {
    let mut analysis = Analysis::new(source, filename, TypeMode::Strict);
    analysis.run();
    analysis.suggestions
}

/// Apply suggestions by inserting/replacing only the annotation text.
///
/// The rewrite is comment- and format-preserving: it does not touch any other
/// byte of the source, keeps CRLF line endings, and is idempotent (applying the
/// suggestions of the rewritten source again is a no-op because the bindings are
/// now annotated).
pub fn apply_suggestions(source: &str, suggestions: &[Suggestion]) -> String {
    let mut edits: Vec<&Suggestion> = suggestions
        .iter()
        .filter(|suggestion| {
            suggestion.applicable
                && (!suggestion.text.is_empty() || suggestion.replacement.is_some())
        })
        .collect();
    // Apply from the end so earlier offsets stay valid.
    edits.sort_by_key(|suggestion| std::cmp::Reverse(suggestion.start));
    let mut out = source.to_string();
    for suggestion in edits {
        if suggestion.start > out.len() || suggestion.end > out.len() {
            continue;
        }
        let replacement = match &suggestion.replacement {
            Some(replacement) => replacement.clone(),
            None => format!(": {}", suggestion.text),
        };
        out.replace_range(suggestion.start..suggestion.end, &replacement);
    }
    out
}

/// Run the strict-typing analysis and return the `HYD03xx` diagnostics.
///
/// Several errors are reported per run; the list is sorted by source position.
/// A mode of [`TypeMode::None`] returns no diagnostics.
pub fn analyze(source: &str, filename: &str, mode: TypeMode) -> Vec<Diagnostic> {
    if mode == TypeMode::None {
        return Vec::new();
    }
    let mut analysis = Analysis::new(source, filename, mode);
    analysis.run();
    analysis.diagnostics
}

/// Like [`analyze`], but parses with the Hydro-native `run` syntax first.
///
/// The default analysis keeps the ordinary Python parser, so `run` stays an
/// identifier there. A Hydro project needs the contextual rewrite to see the
/// entry module at all.
pub fn analyze_hydro(source: &str, filename: &str, mode: TypeMode) -> Vec<Diagnostic> {
    if mode == TypeMode::None {
        return Vec::new();
    }
    let mut analysis = Analysis::new(source, filename, mode);
    if let Ok((module, _templates, _syntax)) =
        crate::run_syntax::parse_hydro_module(source, filename)
    {
        analysis.run_module(&module);
    }
    analysis.diagnostics
}

/// Render diagnostics in the cargo/rustc style used by the snapshots and by
/// `tea check` (which has its own renderer with the same contract).
pub fn render_diagnostics(diagnostics: &[Diagnostic], source: &str) -> String {
    let mut out = String::new();
    let lines: Vec<&str> = source.lines().collect();
    for diagnostic in diagnostics {
        out.push_str(&format!(
            "error[{}]: {}\n",
            diagnostic.code, diagnostic.message
        ));
        out.push_str(&format!(
            "  --> {}:{}:{}\n",
            diagnostic.file, diagnostic.line, diagnostic.col
        ));
        out.push_str("   |\n");
        let number = diagnostic.line.to_string();
        let padding = " ".repeat(number.len());
        if let Some(line) = lines.get(diagnostic.line.saturating_sub(1) as usize) {
            out.push_str(&format!(" {number} | {line}\n"));
            let caret_len = diagnostic.caret_len() as usize;
            out.push_str(&format!(
                " {padding} | {}{}\n",
                " ".repeat(diagnostic.col.saturating_sub(1) as usize),
                "^".repeat(caret_len.max(1))
            ));
        }
        out.push_str("   |\n");
        if let Some(help) = &diagnostic.help {
            out.push_str(&format!("   = help: {help}\n"));
        }
        out.push('\n');
    }
    out
}

// -------------------------------------------------------------------------
// Analysis
// -------------------------------------------------------------------------

struct ParamSig {
    name: String,
    annotation: Option<AnnType>,
    /// Byte offset just past the parameter name (insertion point).
    name_end: usize,
}

struct FuncSig {
    name: String,
    params: Vec<ParamSig>,
    return_ann: Option<AnnType>,
    /// Byte offset just past the argument list (where ` -> T` is inserted).
    args_end: usize,
    is_public: bool,
}

struct Analysis<'a> {
    source: &'a str,
    filename: &'a str,
    mode: TypeMode,
    functions: HashMap<String, FuncSig>,
    /// Callee name -> every positional argument type observed at a call site.
    calls: HashMap<String, Vec<Vec<AnnType>>>,
    diagnostics: Vec<Diagnostic>,
    suggestions: Vec<Suggestion>,
}

impl<'a> Analysis<'a> {
    fn new(source: &'a str, filename: &'a str, mode: TypeMode) -> Analysis<'a> {
        Analysis {
            source,
            filename,
            mode,
            functions: HashMap::new(),
            calls: HashMap::new(),
            diagnostics: Vec::new(),
            suggestions: Vec::new(),
        }
    }

    fn run(&mut self) {
        let Ok((module, _templates)) = crate::parse_module(self.source, self.filename) else {
            return;
        };
        self.run_module(&module);
    }

    fn run_module(&mut self, module: &ast::ModModule) {
        self.collect_functions(&module.body);
        self.collect_calls(&module.body);
        self.analyze_block(&module.body, Scope::Module);
        self.diagnostics.sort_by_key(|a| (a.line, a.col, a.code));
        self.diagnostics.dedup();
        self.suggestions.sort_by_key(|a| (a.line, a.col));
    }

    fn text(&self, range: TextRange) -> &'a str {
        let start = usize::from(range.start()).min(self.source.len());
        let end = usize::from(range.end()).min(self.source.len());
        self.source.get(start..end).unwrap_or("")
    }

    fn collect_functions(&mut self, body: &[ast::Stmt<TextRange>]) {
        for stmt in body {
            match stmt {
                ast::Stmt::FunctionDef(def) => {
                    let (start, end) = self.function_span(def.range, &def.body);
                    let sig =
                        self.signature(def.name.as_str(), &def.args, &def.returns, start, end);
                    self.functions.insert(sig.name.clone(), sig);
                    self.collect_functions(&def.body);
                }
                ast::Stmt::AsyncFunctionDef(def) => {
                    let (start, end) = self.function_span(def.range, &def.body);
                    let sig =
                        self.signature(def.name.as_str(), &def.args, &def.returns, start, end);
                    self.functions.insert(sig.name.clone(), sig);
                    self.collect_functions(&def.body);
                }
                ast::Stmt::ClassDef(def) => self.collect_functions(&def.body),
                _ => {}
            }
        }
    }

    /// Byte span `[def_start, body_start)` of a function header, used to find
    /// the signature colon for a missing return annotation.
    fn function_span(&self, range: TextRange, body: &[ast::Stmt<TextRange>]) -> (usize, usize) {
        let start = usize::from(range.start());
        let end = body
            .first()
            .map(|stmt| usize::from(stmt.range().start()))
            .unwrap_or_else(|| usize::from(range.end()))
            .min(self.source.len());
        (start, end)
    }

    fn signature(
        &self,
        name: &str,
        args: &ast::Arguments<TextRange>,
        returns: &Option<Box<ast::Expr<TextRange>>>,
        def_start: usize,
        body_start: usize,
    ) -> FuncSig {
        let mut params = Vec::new();
        let mut push = |arg: &ast::Arg<TextRange>| {
            let name_end = usize::from(arg.range.end());
            params.push(ParamSig {
                name: arg.arg.to_string(),
                annotation: arg
                    .annotation
                    .as_ref()
                    .map(|annotation| AnnType::parse(self.text(annotation.range()))),
                name_end,
            });
        };
        for arg in &args.posonlyargs {
            push(&arg.def);
        }
        for arg in &args.args {
            push(&arg.def);
        }
        if let Some(vararg) = &args.vararg {
            push(vararg);
        }
        for arg in &args.kwonlyargs {
            push(&arg.def);
        }
        if let Some(kwarg) = &args.kwarg {
            push(kwarg);
        }
        // Insertion point for a missing ` -> T`: the signature colon that ends
        // the header. The last `:` between the `def` and the first body
        // statement is the signature colon (any `:` in a default value is
        // nested inside parentheses before it).
        let header = self.source.get(def_start..body_start).unwrap_or_default();
        let args_end = def_start + header.rfind(':').unwrap_or(header.len());
        FuncSig {
            name: name.to_string(),
            params,
            return_ann: returns
                .as_ref()
                .map(|returns| AnnType::parse(self.text(returns.range()))),
            args_end,
            is_public: !name.starts_with('_'),
        }
    }

    fn collect_calls(&mut self, body: &[ast::Stmt<TextRange>]) {
        for stmt in body {
            self.collect_calls_stmt(stmt);
        }
    }

    fn collect_calls_stmt(&mut self, stmt: &ast::Stmt<TextRange>) {
        match stmt {
            ast::Stmt::Expr(expr) => self.collect_calls_expr(&expr.value),
            ast::Stmt::Assign(assign) => {
                self.collect_calls_expr(&assign.value);
                for target in &assign.targets {
                    self.collect_calls_expr(target);
                }
            }
            ast::Stmt::AnnAssign(assign) => {
                if let Some(value) = &assign.value {
                    self.collect_calls_expr(value);
                }
            }
            ast::Stmt::AugAssign(assign) => self.collect_calls_expr(&assign.value),
            ast::Stmt::Return(ret) => {
                if let Some(value) = &ret.value {
                    self.collect_calls_expr(value);
                }
            }
            ast::Stmt::If(if_stmt) => {
                self.collect_calls_expr(&if_stmt.test);
                self.collect_calls(&if_stmt.body);
                self.collect_calls(&if_stmt.orelse);
            }
            ast::Stmt::For(for_stmt) => {
                self.collect_calls_expr(&for_stmt.iter);
                self.collect_calls(&for_stmt.body);
                self.collect_calls(&for_stmt.orelse);
            }
            ast::Stmt::While(while_stmt) => {
                self.collect_calls_expr(&while_stmt.test);
                self.collect_calls(&while_stmt.body);
                self.collect_calls(&while_stmt.orelse);
            }
            ast::Stmt::With(with_stmt) => {
                for item in &with_stmt.items {
                    self.collect_calls_expr(&item.context_expr);
                }
                self.collect_calls(&with_stmt.body);
            }
            ast::Stmt::Try(try_stmt) => {
                self.collect_calls(&try_stmt.body);
                for handler in &try_stmt.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    self.collect_calls(&handler.body);
                }
                self.collect_calls(&try_stmt.orelse);
                self.collect_calls(&try_stmt.finalbody);
            }
            ast::Stmt::FunctionDef(def) => {
                for stmt in &def.body {
                    self.collect_calls_stmt(stmt);
                }
            }
            ast::Stmt::AsyncFunctionDef(def) => {
                for stmt in &def.body {
                    self.collect_calls_stmt(stmt);
                }
            }
            ast::Stmt::ClassDef(def) => self.collect_calls(&def.body),
            _ => {}
        }
    }

    fn collect_calls_expr(&mut self, expr: &ast::Expr<TextRange>) {
        match expr {
            ast::Expr::Call(call) => {
                if let ast::Expr::Name(name) = call.func.as_ref() {
                    let arguments: Vec<Option<AnnType>> =
                        call.args.iter().map(|arg| self.infer_type(arg)).collect();
                    self.calls.entry(name.id.to_string()).or_default().push(
                        arguments
                            .iter()
                            .map(|arg| arg.clone().unwrap_or(AnnType::Any))
                            .collect(),
                    );
                    // Validate a call to a locally declared function against its
                    // written parameter types (HYD0302).
                    if let Some(params) = self.functions.get(name.id.as_str()).map(|sig| {
                        sig.params
                            .iter()
                            .map(|param| (param.annotation.clone(), param.name.clone()))
                            .collect::<Vec<_>>()
                    }) {
                        for (index, (argument, got)) in
                            call.args.iter().zip(arguments.iter()).enumerate()
                        {
                            let Some((Some(expected), _)) = params.get(index).cloned() else {
                                continue;
                            };
                            let Some(got) = got else { continue };
                            if expected.accepts(got) {
                                continue;
                            }
                            let (line, col) =
                                line_col(self.source, usize::from(argument.range().start()));
                            let end_col = col + usize::from(argument.range().len()) as u32;
                            self.diagnostics.push(self.diagnostic(
                                strict_codes::ARGUMENT,
                                line,
                                col,
                                end_col,
                                format!(
                                    "type mismatch: expected `{}`, found `{}`",
                                    expected.render(),
                                    got.render()
                                ),
                                format!(
                                    "argument to `{}` is declared as `{}`; change the argument or the parameter annotation",
                                    name.id,
                                    expected.render()
                                ),
                            ));
                        }
                    }
                }
                self.collect_calls_expr(&call.func);
                for arg in &call.args {
                    self.collect_calls_expr(arg);
                }
                for keyword in &call.keywords {
                    self.collect_calls_expr(&keyword.value);
                }
            }
            ast::Expr::BinOp(bin) => {
                self.collect_calls_expr(&bin.left);
                self.collect_calls_expr(&bin.right);
            }
            ast::Expr::BoolOp(bool_op) => {
                for value in &bool_op.values {
                    self.collect_calls_expr(value);
                }
            }
            ast::Expr::UnaryOp(unary) => self.collect_calls_expr(&unary.operand),
            ast::Expr::IfExp(if_exp) => {
                self.collect_calls_expr(&if_exp.test);
                self.collect_calls_expr(&if_exp.body);
                self.collect_calls_expr(&if_exp.orelse);
            }
            ast::Expr::List(list) => {
                for element in &list.elts {
                    self.collect_calls_expr(element);
                }
            }
            ast::Expr::Tuple(tuple) => {
                for element in &tuple.elts {
                    self.collect_calls_expr(element);
                }
            }
            ast::Expr::Set(set) => {
                for element in &set.elts {
                    self.collect_calls_expr(element);
                }
            }
            ast::Expr::Dict(dict) => {
                for value in &dict.values {
                    self.collect_calls_expr(value);
                }
            }
            ast::Expr::Subscript(subscript) => {
                self.collect_calls_expr(&subscript.value);
                self.collect_calls_expr(&subscript.slice);
            }
            ast::Expr::Attribute(attribute) => self.collect_calls_expr(&attribute.value),
            ast::Expr::Compare(compare) => {
                self.collect_calls_expr(&compare.left);
                for comparator in &compare.comparators {
                    self.collect_calls_expr(comparator);
                }
            }
            ast::Expr::ListComp(comp) => {
                self.collect_calls_expr(&comp.elt);
                for generator in &comp.generators {
                    self.collect_calls_expr(&generator.iter);
                }
            }
            ast::Expr::GeneratorExp(comp) => {
                self.collect_calls_expr(&comp.elt);
                for generator in &comp.generators {
                    self.collect_calls_expr(&generator.iter);
                }
            }
            ast::Expr::Starred(starred) => self.collect_calls_expr(&starred.value),
            ast::Expr::NamedExpr(named) => self.collect_calls_expr(&named.value),
            _ => {}
        }
    }

    fn analyze_block(&mut self, body: &[ast::Stmt<TextRange>], scope: Scope) {
        let mut declared: HashSet<String> = HashSet::new();
        for stmt in body {
            self.analyze_stmt(stmt, scope, &mut declared);
        }
    }

    fn analyze_stmt(
        &mut self,
        stmt: &ast::Stmt<TextRange>,
        scope: Scope,
        declared: &mut HashSet<String>,
    ) {
        match stmt {
            ast::Stmt::FunctionDef(def) => {
                let (start, end) = self.function_span(def.range, &def.body);
                self.analyze_function(
                    def.name.as_str(),
                    &def.args,
                    &def.returns,
                    &def.body,
                    start,
                    end,
                );
                self.analyze_block(&def.body, Scope::Function);
            }
            ast::Stmt::AsyncFunctionDef(def) => {
                let (start, end) = self.function_span(def.range, &def.body);
                self.analyze_function(
                    def.name.as_str(),
                    &def.args,
                    &def.returns,
                    &def.body,
                    start,
                    end,
                );
                self.analyze_block(&def.body, Scope::Function);
            }
            ast::Stmt::ClassDef(def) => {
                self.analyze_block(&def.body, Scope::Class);
            }
            ast::Stmt::AnnAssign(assign) => {
                let (line, col) =
                    line_col(self.source, usize::from(assign.annotation.range().start()));
                let ann = AnnType::parse(self.text(assign.annotation.range()));
                let (ann_line, ann_col, ann_end) = {
                    let (l, c) =
                        line_col(self.source, usize::from(assign.annotation.range().start()));
                    (
                        l,
                        c,
                        c + usize::from(assign.annotation.range().len()) as u32,
                    )
                };
                let _ = (line, col);
                if let ast::Expr::Name(name) = assign.target.as_ref() {
                    declared.insert(name.id.to_string());
                }
                if let Some(value) = &assign.value {
                    self.check_typed_value(
                        &ann,
                        value,
                        (ann_line, ann_col, ann_end),
                        assign.simple,
                    );
                }
            }
            ast::Stmt::Assign(assign) => {
                self.analyze_assign(assign, scope, declared);
            }
            ast::Stmt::AugAssign(assign) => self.collect_calls_expr(&assign.value),
            ast::Stmt::Return(ret) => {
                // Return types are checked in `analyze_function`.
                let _ = ret;
            }
            ast::Stmt::If(if_stmt) => {
                self.analyze_block(&if_stmt.body, scope);
                self.analyze_block(&if_stmt.orelse, scope);
            }
            ast::Stmt::For(for_stmt) => {
                // The loop target infers its type from the iterable (exempt).
                if let ast::Expr::Name(name) = for_stmt.target.as_ref() {
                    declared.insert(name.id.to_string());
                }
                self.analyze_block(&for_stmt.body, scope);
                self.analyze_block(&for_stmt.orelse, scope);
            }
            ast::Stmt::While(while_stmt) => {
                self.analyze_block(&while_stmt.body, scope);
                self.analyze_block(&while_stmt.orelse, scope);
            }
            ast::Stmt::With(with_stmt) => {
                for item in &with_stmt.items {
                    if let Some(optional_vars) = &item.optional_vars {
                        if let ast::Expr::Name(name) = optional_vars.as_ref() {
                            declared.insert(name.id.to_string());
                        }
                    }
                }
                self.analyze_block(&with_stmt.body, scope);
            }
            ast::Stmt::Try(try_stmt) => {
                self.analyze_block(&try_stmt.body, scope);
                for handler in &try_stmt.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if let Some(name) = &handler.name {
                        declared.insert(name.to_string());
                    }
                    self.analyze_block(&handler.body, scope);
                }
                self.analyze_block(&try_stmt.orelse, scope);
                self.analyze_block(&try_stmt.finalbody, scope);
            }
            _ => {}
        }
    }

    fn analyze_function(
        &mut self,
        name: &str,
        args: &ast::Arguments<TextRange>,
        returns: &Option<Box<ast::Expr<TextRange>>>,
        body: &[ast::Stmt<TextRange>],
        def_start: usize,
        body_start: usize,
    ) {
        let sig = self.signature(name, args, returns, def_start, body_start);
        let public = sig.is_public;
        if self.mode == TypeMode::None {
            return;
        }
        // `implied` still type-checks (annotations are checked, wrong types are
        // diagnosed) but only requires written signatures at public API
        // boundaries; locals and private helpers are inferred.
        let check_signature = match self.mode {
            TypeMode::Strict => true,
            TypeMode::Implied => public,
            TypeMode::None => false,
        };
        // `self`/`cls` are exempt.
        let mut is_method = false;
        for param in &sig.params {
            if param.name == "self" || param.name == "cls" {
                is_method = true;
                break;
            }
        }
        if check_signature {
            for (index, param) in sig.params.iter().enumerate() {
                if is_method && index == 0 {
                    continue;
                }
                if param.annotation.is_some() {
                    continue;
                }
                let (line, col) =
                    line_col(self.source, param.name_end.saturating_sub(param.name.len()));
                let inferred = self.infer_parameter(name, index);
                let (text, confidence, applicable, reason) = match inferred {
                    Some((ty, confidence, reason)) => (ty.render(), confidence, true, reason),
                    None => (
                        "Any".to_string(),
                        // A vararg element type is genuinely ambiguous.
                        0.0,
                        false,
                        "no call site or literal gives a definite type".to_string(),
                    ),
                };
                let help = if applicable {
                    format!(
                        "add a type annotation, e.g. `{}: {}` ({reason})",
                        param.name, text
                    )
                } else {
                    format!("add a type annotation for `{}`; {reason}", param.name)
                };
                self.diagnostics.push(self.diagnostic(
                    strict_codes::MISSING,
                    line,
                    col,
                    col + param.name.len() as u32,
                    format!("missing type annotation for parameter `{}`", param.name),
                    help,
                ));
                self.suggestions.push(Suggestion {
                    line,
                    col,
                    end_col: col + param.name.len() as u32,
                    start: param.name_end,
                    end: param.name_end,
                    text,
                    replacement: None,
                    file: None,
                    confidence,
                    applicable,
                    reason,
                    kind: SuggestionKind::Parameter,
                });
            }
            // Return annotation: required when the body returns a value.
            let returns_value = function_returns_value(body);
            if sig.return_ann.is_none() && returns_value {
                let inferred = self.infer_return_type(body);
                let (line, col) = line_col(self.source, sig.args_end.saturating_sub(1));
                let (text, confidence, applicable, reason) = match inferred {
                    Some((ty, confidence, reason)) => (ty.render(), confidence, true, reason),
                    None => (
                        "Any".to_string(),
                        0.0,
                        false,
                        "no return statement gives a definite type".to_string(),
                    ),
                };
                let help = format!("add a return type, e.g. `-> {text}` ({reason})");
                self.diagnostics.push(self.diagnostic(
                    strict_codes::MISSING,
                    line,
                    col,
                    col + 1,
                    format!("missing return type annotation for function `{name}`"),
                    help,
                ));
                self.suggestions.push(Suggestion {
                    line,
                    col,
                    end_col: col + 1,
                    start: sig.args_end,
                    end: sig.args_end,
                    text,
                    replacement: None,
                    file: None,
                    confidence,
                    applicable,
                    reason,
                    kind: SuggestionKind::Return,
                });
            }
        }
        // Check return statements against a declared return type.
        if let Some(expected) = &sig.return_ann {
            self.check_returns(expected, body);
        }
        // Local variable annotations (strict: all; implied: none).
        if self.mode == TypeMode::Strict {
            self.check_locals(body);
        }
    }

    fn check_locals(&mut self, body: &[ast::Stmt<TextRange>]) {
        let mut declared: HashSet<String> = HashSet::new();
        for stmt in body {
            match stmt {
                ast::Stmt::FunctionDef(_)
                | ast::Stmt::AsyncFunctionDef(_)
                | ast::Stmt::ClassDef(_) => continue,
                ast::Stmt::Assign(assign) => {
                    // Only a single simple-name target can be annotated in
                    // place; tuple unpacking is exempt by design.
                    if assign.targets.len() != 1 {
                        continue;
                    }
                    let ast::Expr::Name(target) = &assign.targets[0] else {
                        continue;
                    };
                    let name = target.id.to_string();
                    if !declared.insert(name.clone()) {
                        continue;
                    }
                    let inferred = self.infer_type(&assign.value);
                    let Some(ty) = inferred else {
                        continue;
                    };
                    let range = target.range();
                    let (line, col) = line_col(self.source, usize::from(range.start()));
                    let end = usize::from(range.end());
                    let reason = "initialised from a value of this type".to_string();
                    self.diagnostics.push(self.diagnostic(
                        strict_codes::MISSING,
                        line,
                        col,
                        col + name.len() as u32,
                        format!("missing type annotation for variable `{name}`"),
                        format!("add a type annotation, e.g. `{name}: {}`", ty.render()),
                    ));
                    self.suggestions.push(Suggestion {
                        line,
                        col,
                        end_col: col + name.len() as u32,
                        start: end,
                        end,
                        text: ty.render(),
                        replacement: None,
                        file: None,
                        confidence: 0.6,
                        applicable: true,
                        reason,
                        kind: SuggestionKind::Variable,
                    });
                }
                ast::Stmt::If(if_stmt) => {
                    self.check_locals(&if_stmt.body);
                    self.check_locals(&if_stmt.orelse);
                }
                ast::Stmt::For(for_stmt) => self.check_locals(&for_stmt.body),
                ast::Stmt::While(while_stmt) => self.check_locals(&while_stmt.body),
                ast::Stmt::With(with_stmt) => self.check_locals(&with_stmt.body),
                ast::Stmt::Try(try_stmt) => {
                    self.check_locals(&try_stmt.body);
                    for handler in &try_stmt.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        self.check_locals(&handler.body);
                    }
                    self.check_locals(&try_stmt.orelse);
                    self.check_locals(&try_stmt.finalbody);
                }
                _ => {}
            }
        }
    }

    fn check_returns(&mut self, expected: &AnnType, body: &[ast::Stmt<TextRange>]) {
        for stmt in body {
            match stmt {
                ast::Stmt::Return(ret) => {
                    let Some(value) = &ret.value else {
                        if !expected.accepts(&AnnType::NoneType) {
                            let (line, col) = line_col(self.source, usize::from(ret.range.start()));
                            self.diagnostics.push(self.diagnostic(
                                strict_codes::RETURN,
                                line,
                                col,
                                col + 6,
                                format!(
                                    "return type mismatch: expected `{}`, found `None`",
                                    expected.render()
                                ),
                                format!("return a value of type `{}`", expected.render()),
                            ));
                        }
                        continue;
                    };
                    if let Some(got) = self.infer_type(value) {
                        self.check_value(expected, &got, value.range(), "return value");
                    }
                }
                ast::Stmt::If(if_stmt) => {
                    self.check_returns(expected, &if_stmt.body);
                    self.check_returns(expected, &if_stmt.orelse);
                }
                ast::Stmt::For(for_stmt) => self.check_returns(expected, &for_stmt.body),
                ast::Stmt::While(while_stmt) => self.check_returns(expected, &while_stmt.body),
                ast::Stmt::With(with_stmt) => self.check_returns(expected, &with_stmt.body),
                ast::Stmt::Try(try_stmt) => {
                    self.check_returns(expected, &try_stmt.body);
                    for handler in &try_stmt.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        self.check_returns(expected, &handler.body);
                    }
                }
                _ => {}
            }
        }
    }

    fn analyze_assign(
        &mut self,
        assign: &ast::StmtAssign<TextRange>,
        _scope: Scope,
        declared: &mut HashSet<String>,
    ) {
        if assign.targets.len() != 1 {
            return;
        }
        let ast::Expr::Name(target) = &assign.targets[0] else {
            return;
        };
        declared.insert(target.id.to_string());
    }

    fn check_typed_value(
        &mut self,
        expected: &AnnType,
        value: &ast::Expr<TextRange>,
        annotation_span: (u32, u32, u32),
        _simple: bool,
    ) {
        let Some(got) = self.infer_type(value) else {
            return;
        };
        if expected.accepts(&got) {
            return;
        }
        let (line, col) = line_col(self.source, usize::from(value.range().start()));
        let end_col = col + usize::from(value.range().len()) as u32;
        let (ann_line, ann_col, ann_end) = annotation_span;
        let _ = (ann_line, ann_col, ann_end);
        let code = if element_mismatch(expected, &got) {
            strict_codes::ELEMENT
        } else {
            strict_codes::ASSIGN
        };
        self.diagnostics.push(self.diagnostic(
            code,
            line,
            col,
            end_col,
            format!(
                "type mismatch: expected `{}`, found `{}`",
                expected.render(),
                got.render()
            ),
            format!(
                "the annotated type is `{}` (annotation at {}:{}:{}); change the value or the annotation",
                expected.render(),
                self.filename,
                ann_line,
                ann_col
            ),
        ));
    }

    fn check_value(&mut self, expected: &AnnType, got: &AnnType, range: TextRange, what: &str) {
        if expected.accepts(got) {
            return;
        }
        let (line, col) = line_col(self.source, usize::from(range.start()));
        let end_col = col + usize::from(range.len()) as u32;
        self.diagnostics.push(self.diagnostic(
            strict_codes::RETURN,
            line,
            col,
            end_col,
            format!(
                "type mismatch: {what} has type `{}`, expected `{}`",
                got.render(),
                expected.render()
            ),
            format!("return a value of type `{}`", expected.render()),
        ));
    }

    fn diagnostic(
        &self,
        code: &'static str,
        line: u32,
        col: u32,
        end_col: u32,
        message: String,
        help: String,
    ) -> Diagnostic {
        Diagnostic::new(self.filename, line, col, message)
            .with_code(code)
            .with_span(end_col)
            .with_help(help)
    }

    /// Infer a parameter's type from the call sites that pass it.
    fn infer_parameter(&self, function: &str, index: usize) -> Option<(AnnType, f32, String)> {
        let calls = self.calls.get(function)?;
        let mut observed = Vec::new();
        for args in calls {
            if let Some(arg) = args.get(index) {
                if !matches!(arg, AnnType::Any) {
                    observed.push(arg.clone());
                }
            }
        }
        if observed.is_empty() {
            return None;
        }
        let joined = join_types(&observed);
        if matches!(joined, AnnType::Any) {
            return None;
        }
        let confidence = if observed.iter().all(|ty| *ty == joined) {
            0.9
        } else {
            0.65
        };
        let reason = if confidence >= 0.9 {
            format!("all call sites pass `{}`", joined.render())
        } else {
            format!("call sites pass a common type `{}`", joined.render())
        };
        Some((joined, confidence, reason))
    }

    /// Infer a function's return type from its `return` expressions.
    fn infer_return_type(&self, body: &[ast::Stmt<TextRange>]) -> Option<(AnnType, f32, String)> {
        let mut observed = Vec::new();
        collect_returns(body, &mut observed, self);
        if observed.is_empty() {
            return None;
        }
        let joined = join_types(&observed);
        if matches!(joined, AnnType::Any) {
            return None;
        }
        let confidence = if observed.iter().all(|ty| *ty == joined) {
            0.9
        } else {
            0.6
        };
        Some((
            joined.clone(),
            confidence,
            format!("returns `{}`", joined.render()),
        ))
    }

    /// Best-effort static type of an expression, used only for suggestions and
    /// literal checks. Returns `Any` when unknown.
    fn infer_type(&self, expr: &ast::Expr<TextRange>) -> Option<AnnType> {
        match expr {
            ast::Expr::Constant(constant) => Some(match &constant.value {
                ast::Constant::Int(_) => AnnType::Int,
                ast::Constant::Float(_) => AnnType::Float,
                ast::Constant::Complex { .. } => AnnType::Complex,
                ast::Constant::Bool(_) => AnnType::Bool,
                ast::Constant::Str(_) => AnnType::Str,
                ast::Constant::Bytes(_) => AnnType::Bytes,
                ast::Constant::None => AnnType::NoneType,
                ast::Constant::Ellipsis => AnnType::Any,
                ast::Constant::Tuple(elements) => {
                    AnnType::Tuple(elements.iter().map(constant_type).collect())
                }
            }),
            ast::Expr::List(list) => Some(AnnType::List(Some(Box::new(join_types_owned(
                list.elts.iter().map(|element| self.infer_type(element)),
            ))))),
            ast::Expr::Tuple(tuple) => Some(AnnType::Tuple(
                tuple
                    .elts
                    .iter()
                    .map(|element| self.infer_type(element).unwrap_or(AnnType::Any))
                    .collect(),
            )),
            ast::Expr::Set(set) => Some(AnnType::Set(Some(Box::new(join_types_owned(
                set.elts.iter().map(|element| self.infer_type(element)),
            ))))),
            ast::Expr::Dict(dict) => {
                let keys =
                    join_types_owned(dict.keys.iter().flatten().map(|key| self.infer_type(key)));
                let values =
                    join_types_owned(dict.values.iter().map(|value| self.infer_type(value)));
                Some(AnnType::Dict(Some(Box::new(keys)), Some(Box::new(values))))
            }
            ast::Expr::BinOp(bin) => {
                let left = self.infer_type(&bin.left)?;
                let right = self.infer_type(&bin.right)?;
                if left == AnnType::Float || right == AnnType::Float {
                    Some(AnnType::Float)
                } else if left == AnnType::Complex || right == AnnType::Complex {
                    Some(AnnType::Complex)
                } else if matches!(left, AnnType::Int | AnnType::Bool)
                    && matches!(right, AnnType::Int | AnnType::Bool)
                {
                    Some(AnnType::Int)
                } else {
                    None
                }
            }
            ast::Expr::UnaryOp(unary) => self.infer_type(&unary.operand),
            ast::Expr::BoolOp(_) | ast::Expr::Compare(_) => Some(AnnType::Bool),
            ast::Expr::IfExp(if_exp) => {
                let body = self.infer_type(&if_exp.body)?;
                let orelse = self.infer_type(&if_exp.orelse)?;
                if body.accepts(&orelse) {
                    Some(body)
                } else if orelse.accepts(&body) {
                    Some(orelse)
                } else {
                    Some(collapse_union(vec![body, orelse]))
                }
            }
            ast::Expr::Call(call) => {
                let ast::Expr::Name(name) = call.func.as_ref() else {
                    return None;
                };
                match name.id.as_str() {
                    "int" => Some(AnnType::Int),
                    "float" => Some(AnnType::Float),
                    "complex" => Some(AnnType::Complex),
                    "bool" => Some(AnnType::Bool),
                    "str" => Some(AnnType::Str),
                    "bytes" => Some(AnnType::Bytes),
                    "list" => Some(AnnType::List(None)),
                    "dict" => Some(AnnType::Dict(None, None)),
                    "set" => Some(AnnType::Set(None)),
                    "tuple" => Some(AnnType::Tuple(Vec::new())),
                    "len" | "ord" | "hash" => Some(AnnType::Int),
                    "range" => Some(AnnType::Instance("range".to_string())),
                    _ => None,
                }
            }
            ast::Expr::Subscript(subscript) => {
                // A `list[int]` used as an expression (e.g. a typing alias).
                if let ast::Expr::Name(name) = subscript.value.as_ref() {
                    let base = match name.id.as_str() {
                        "list" | "List" => "list",
                        "dict" | "Dict" => "dict",
                        "set" | "Set" => "set",
                        "tuple" | "Tuple" => "tuple",
                        _ => return None,
                    };
                    return Some(AnnType::parse(&format!(
                        "{}[{}]",
                        base,
                        self.text(subscript.slice.range())
                    )));
                }
                None
            }
            _ => None,
        }
    }
}

fn constant_type(constant: &ast::Constant) -> AnnType {
    match constant {
        ast::Constant::Int(_) => AnnType::Int,
        ast::Constant::Float(_) => AnnType::Float,
        ast::Constant::Complex { .. } => AnnType::Complex,
        ast::Constant::Bool(_) => AnnType::Bool,
        ast::Constant::Str(_) => AnnType::Str,
        ast::Constant::Bytes(_) => AnnType::Bytes,
        ast::Constant::None => AnnType::NoneType,
        ast::Constant::Ellipsis => AnnType::Any,
        ast::Constant::Tuple(elements) => {
            AnnType::Tuple(elements.iter().map(constant_type).collect())
        }
    }
}

fn join_types_owned<I: Iterator<Item = Option<AnnType>>>(types: I) -> AnnType {
    let types: Vec<AnnType> = types.map(|ty| ty.unwrap_or(AnnType::Any)).collect();
    join_types(&types)
}

fn join_types(types: &[AnnType]) -> AnnType {
    if types.is_empty() {
        return AnnType::Any;
    }
    if types.iter().all(|ty| matches!(ty, AnnType::Any)) {
        return AnnType::Any;
    }
    let concrete: Vec<&AnnType> = types
        .iter()
        .filter(|ty| !matches!(ty, AnnType::Any))
        .collect();
    let first = concrete[0];
    if concrete.iter().all(|ty| *ty == first) {
        return first.clone();
    }
    if concrete.iter().all(|ty| {
        matches!(
            ty,
            AnnType::Int | AnnType::Float | AnnType::Complex | AnnType::Bool
        )
    }) {
        if concrete.iter().any(|ty| matches!(ty, AnnType::Complex)) {
            return AnnType::Complex;
        }
        if concrete.iter().any(|ty| matches!(ty, AnnType::Float)) {
            return AnnType::Float;
        }
        return AnnType::Int;
    }
    // Prefer a parameterized list/dict/set when one is present.
    if let Some(first) = concrete.first() {
        if matches!(
            first,
            AnnType::List(_) | AnnType::Dict(_, _) | AnnType::Set(_)
        ) && concrete
            .iter()
            .all(|ty| std::mem::discriminant(*ty) == std::mem::discriminant(first))
        {
            return (*first).clone();
        }
    }
    collapse_union(concrete.into_iter().cloned().collect())
}

fn element_mismatch(expected: &AnnType, got: &AnnType) -> bool {
    matches!(
        (expected, got),
        (AnnType::List(_), AnnType::List(_))
            | (AnnType::Set(_), AnnType::Set(_))
            | (AnnType::Dict(_, _), AnnType::Dict(_, _))
            | (AnnType::Tuple(_), AnnType::Tuple(_))
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Module,
    Function,
    Class,
}

/// Whether a function body contains a `return` with a value.
fn function_returns_value(body: &[ast::Stmt<TextRange>]) -> bool {
    body.iter().any(|stmt| match stmt {
        ast::Stmt::Return(ret) => ret.value.is_some(),
        ast::Stmt::If(if_stmt) => {
            function_returns_value(&if_stmt.body) || function_returns_value(&if_stmt.orelse)
        }
        ast::Stmt::For(for_stmt) => function_returns_value(&for_stmt.body),
        ast::Stmt::While(while_stmt) => function_returns_value(&while_stmt.body),
        ast::Stmt::With(with_stmt) => function_returns_value(&with_stmt.body),
        ast::Stmt::Try(try_stmt) => {
            function_returns_value(&try_stmt.body)
                || try_stmt.handlers.iter().any(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    function_returns_value(&handler.body)
                })
        }
        _ => false,
    })
}

fn collect_returns(body: &[ast::Stmt<TextRange>], out: &mut Vec<AnnType>, analysis: &Analysis<'_>) {
    for stmt in body {
        match stmt {
            ast::Stmt::Return(ret) => {
                if let Some(value) = &ret.value {
                    out.push(analysis.infer_type(value).unwrap_or(AnnType::Any));
                }
            }
            ast::Stmt::If(if_stmt) => {
                collect_returns(&if_stmt.body, out, analysis);
                collect_returns(&if_stmt.orelse, out, analysis);
            }
            ast::Stmt::For(for_stmt) => collect_returns(&for_stmt.body, out, analysis),
            ast::Stmt::While(while_stmt) => collect_returns(&while_stmt.body, out, analysis),
            ast::Stmt::With(with_stmt) => collect_returns(&with_stmt.body, out, analysis),
            ast::Stmt::Try(try_stmt) => {
                collect_returns(&try_stmt.body, out, analysis);
                for handler in &try_stmt.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    collect_returns(&handler.body, out, analysis);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(diagnostics: &[Diagnostic]) -> Vec<&str> {
        diagnostics.iter().map(|d| d.message.as_str()).collect()
    }

    #[test]
    fn parses_parameterized_annotations() {
        assert_eq!(
            AnnType::parse("list[int]"),
            AnnType::List(Some(Box::new(AnnType::Int)))
        );
        assert_eq!(
            AnnType::parse("dict[str, int]"),
            AnnType::Dict(Some(Box::new(AnnType::Str)), Some(Box::new(AnnType::Int)))
        );
        assert_eq!(
            AnnType::parse("int | None"),
            AnnType::Optional(Box::new(AnnType::Int))
        );
        assert_eq!(
            AnnType::parse("Optional[list[str]]"),
            AnnType::Optional(Box::new(AnnType::List(Some(Box::new(AnnType::Str)))))
        );
    }

    #[test]
    fn numeric_tower_is_accepted() {
        assert!(AnnType::Float.accepts(&AnnType::Int));
        assert!(AnnType::Int.accepts(&AnnType::Bool));
        assert!(!AnnType::Int.accepts(&AnnType::Str));
        assert!(AnnType::List(Some(Box::new(AnnType::Int)))
            .accepts(&AnnType::List(Some(Box::new(AnnType::Bool)))));
        assert!(!AnnType::List(Some(Box::new(AnnType::Int)))
            .accepts(&AnnType::List(Some(Box::new(AnnType::Str)))));
    }

    #[test]
    fn pragma_is_read_from_the_leading_comment_block() {
        assert_eq!(
            mode_pragma("# hydro: types=none\nx = 1\n"),
            Some(TypeMode::None)
        );
        assert_eq!(
            mode_pragma("#!/usr/bin/env tea\n# hydro: types=implied\n"),
            Some(TypeMode::Implied)
        );
        assert_eq!(mode_pragma("x = 1\n"), None);
    }

    #[test]
    fn missing_parameter_is_reported_with_a_suggestion() {
        let source = "def add(a, b):\n    return a + b\n";
        let diagnostics = analyze(source, "add.py", TypeMode::Strict);
        assert_eq!(diagnostics[0].code, strict_codes::MISSING);
        assert!(diagnostics
            .iter()
            .any(|d| d.message.contains("parameter `a`")));
        assert!(diagnostics
            .iter()
            .any(|d| d.message.contains("parameter `b`")));
    }

    #[test]
    fn named_call_sites_lower_to_a_definite_suggestion() {
        let source = "def greet(name):\n    return name\n\ngreet(\"hi\")\n";
        let suggestions = suggest_annotations(source, "greet.py");
        let parameter = suggestions
            .iter()
            .find(|s| s.kind == SuggestionKind::Parameter)
            .expect("parameter suggestion");
        assert_eq!(parameter.text, "str");
        assert!(parameter.applicable);
        assert!(parameter.confidence >= 0.9);
    }

    #[test]
    fn apply_is_idempotent_and_preserves_formatting() {
        let source =
            "def add(a, b):\n    # keep this comment\n    return a + b\n\nadd(\"x\", \"y\")\n";
        let suggestions = suggest_annotations(source, "add.py");
        let fixed = apply_suggestions(source, &suggestions);
        assert!(fixed.contains("def add(a: str, b: str)"));
        assert!(fixed.contains("# keep this comment"));
        let again = apply_suggestions(&fixed, &suggest_annotations(&fixed, "add.py"));
        assert_eq!(fixed, again);
    }

    #[test]
    fn apply_preserves_crlf() {
        let source = "def f(x):\r\n    return x\r\n\r\nf(\"hi\")\r\n";
        let suggestions = suggest_annotations(source, "crlf.py");
        let fixed = apply_suggestions(source, &suggestions);
        assert!(fixed.contains("def f(x: str)"));
        assert!(fixed.contains("\r\n"));
        assert!(!fixed.contains("\n\n"));
    }

    #[test]
    fn wrong_argument_literal_is_a_diagnostic() {
        let source = "def add(a: int, b: int) -> int:\n    return a + b\n\nadd(1, \"x\")\n";
        let diagnostics = analyze(source, "call.py", TypeMode::Strict);
        assert!(
            diagnostics.iter().any(|d| d.code == strict_codes::ARGUMENT
                && d.message.contains("expected `int`")
                && d.message.contains("found `str`")),
            "{:?}",
            messages(&diagnostics)
        );
    }

    #[test]
    fn return_literal_mismatch_is_a_diagnostic() {
        let source = "def f(x: int) -> int:\n    return \"no\"\n";
        let diagnostics = analyze(source, "ret.py", TypeMode::Strict);
        assert!(diagnostics.iter().any(|d| d.code == strict_codes::RETURN));
    }

    #[test]
    fn annotated_assignment_element_mismatch_is_a_diagnostic() {
        let source = "xs: list[int] = [1, \"two\"]\n";
        let diagnostics = analyze(source, "elem.py", TypeMode::Strict);
        assert!(diagnostics.iter().any(|d| d.code == strict_codes::ELEMENT));
    }

    #[test]
    fn implied_mode_skips_private_signatures() {
        let source = "def _helper(a):\n    return a\n\ndef public(a):\n    return a\n";
        let diagnostics = analyze(source, "implied.py", TypeMode::Implied);
        assert!(diagnostics
            .iter()
            .any(|d| d.message.contains("parameter `a`") && d.line == 4));
        assert!(!diagnostics.iter().any(|d| d.line == 1));
    }

    #[test]
    fn malformed_source_does_not_panic() {
        assert!(analyze("def broken(", "bad.py", TypeMode::Strict).is_empty());
        assert!(suggest_annotations("def broken(", "bad.py").is_empty());
    }
}
