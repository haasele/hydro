//! Runtime Python compiler and evaluator behind `compile`, `exec` and `eval`.
//!
//! Hydro normally consumes Python source ahead of time: the frontend parses,
//! type-checks and lowers it, and codegen emits machine code. The standard
//! library nevertheless compiles snippets at run time (`test.support`,
//! `typing_inspection`, `six`, dataclass factories, doctest-style probes), so
//! the runtime needs a real path that parses and executes source *now*.
//!
//! # Architecture
//!
//! This module is deliberately self-contained: it depends on the workspace
//! parser (`hydro-python-parser`) but not on `hydro-frontend` or
//! `hydro-interp`. The dependency direction forbids the latter
//! (`hydro-interp` already depends on this crate) and the typed frontend
//! rejects the dynamically typed, unbound-name programs `exec`/`eval` must
//! accept. The evaluator therefore walks the RustPython AST directly and
//! expresses every value as a runtime tagged `i64`, using the same operators,
//! containers, call binder, exception machinery and import loader the
//! generated code uses.
//!
//! * [`builtin_compile`] parses source (str/bytes, PEP 263 encoded) into a
//!   code object. The compiled unit is kept in a process-wide table keyed by
//!   the code object's identity; the object is rooted for the process
//!   lifetime so its identity cannot be recycled.
//! * [`builtin_exec`] / [`builtin_eval`] accept source text, bytes or such a
//!   code object, resolve the namespace arguments, and run the unit.
//!
//! # Functions defined by dynamic source
//!
//! A `def` executed here becomes an ordinary runtime function value. Since
//! this crate cannot add a `FunctionBody` variant (the value model is owned
//! elsewhere), the function is materialised as a
//! [`crate::value::FunctionBody::Wrapper`] whose entry point is the shared
//! [`dyn_full_entry`] trampoline. The compiled definition is identified by a
//! tagged integer in the function's signature, alongside the defining
//! namespace and closure environments, so the entry point can recover the
//! body from the registry without embedding a Rust pointer per function. The
//! runtime keyword binder fills defaults, `*args`, keyword-only slots and
//! `**kwargs` before the trampoline runs, exactly as it does for generated
//! code; `FUNCTION_FLAG_VARARGS | FUNCTION_FLAG_DYNAMIC_DEFAULTS` routes every
//! call through that binder.
//!
//! # Generators defined by dynamic source
//!
//! A `def` (or `lambda`) whose own scope contains `yield`/`yield from` is
//! created with `FUNCTION_FLAG_GENERATOR`. The shared binder already turns a
//! call to such a value into a lazy fiber whose body entry is the same
//! [`dyn_full_entry`] trampoline, so the defining namespace, closure
//! environments and bound arguments travel in the fiber's argument vector.
//! `yield` evaluates its operand and calls [`crate::fiber::yield_value`],
//! which suspends the fiber stack with the evaluator frames intact; `yield
//! from` delegates to [`crate::fiber::yield_from_value`]. Laziness, `send()`,
//! `throw()`, `close()`, PEP 479 wrapping of an escaping `StopIteration` and
//! `gi_*` introspection therefore all come from the ordinary fiber paths.
//!
//! # Rooting
//!
//! Every value the evaluator holds across a runtime call is registered on a
//! growable shadow root frame ([`Roots`]) owned by the active [`Interp`].
//! Values are returned to the caller unrooted and the caller roots them
//! immediately, which is allocation-free. Statement boundaries truncate the
//! frame, so loops do not grow the root stack without bound.
//!
//! # Scope model
//!
//! Module/`exec` namespaces are real dicts. A function body gets a fresh
//! locals dict plus a chain of captured environment dicts (innermost first),
//! then the globals dict, then `builtins`. `nonlocal` assignment is not
//! supported by the evaluator (reads through the captured chain are), and any
//! construct the evaluator cannot execute raises the real tagged error
//! (`NotImplementedError` for a valid-but-unsupported form, `SyntaxError` for
//! invalid source) instead of silently doing nothing.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use hydro_ir::{BinOp, Builtin, ExcKind, ParamKind, UnOp};
use num_bigint::BigInt;
use rustpython_parser::ast::Ranged;
use rustpython_parser::lexer::{lex_starts_at, LexicalErrorType};
use rustpython_parser::template::TemplateString;
use rustpython_parser::text_size::{TextRange, TextSize};
use rustpython_parser::type_params::TypeParamDefaults;
use rustpython_parser::{ast, parse, parse_tokens, Mode, ParseError, ParseErrorType, Tok};

use crate::core::builtins as runtime_builtins;
use crate::core::globals;
use crate::{abi, container, exc, fiber, heap, iter, methods, modules, ops, value};

/// Hidden signature-slot names. They cannot collide with a Python identifier,
/// so user keyword arguments never bind them.
const HIDDEN_ID: &str = "\u{0}hydro-id";
const HIDDEN_GLOBALS: &str = "\u{0}hydro-globals";
const HIDDEN_ENV: &str = "\u{0}hydro-env";

/// Source mode of one compiled unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum UnitMode {
    Exec,
    Eval,
    Single,
}

/// Identity of one `compile()` result, used so repeated compilations of the
/// same source observe the same code object. CPython code objects compare by
/// value; the runtime code object has no structural comparison, so identical
/// compilations share the value instead.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CompileKey {
    source: String,
    filename: String,
    mode: UnitMode,
    /// Flags that can affect the resulting code object (`PyCF_DONT_IMPLY_DEDENT`
    /// and `PyCF_ALLOW_INCOMPLETE_INPUT` only change how input is accepted, not
    /// the compiled unit, so they are excluded).
    flags: i64,
}

/// One compiled source unit. The AST is owned here for the process lifetime
/// while a code object produced by [`builtin_compile`] refers to it.
struct Unit {
    mode: UnitMode,
    filename: String,
    first_line: u32,
    /// Bit set of `compile()` flags; kept for introspection and `__future__`
    /// compatibility. Execution does not depend on it.
    flags: i64,
    module: ast::Mod,
    source: String,
    /// PEP 750 template literals referenced by placeholder `Name` nodes in
    /// `module`.
    templates: Arc<Vec<TemplateString>>,
}

/// Process-wide code-object table.
struct CodeUnits {
    units: Vec<Arc<Unit>>,
    by_code: HashMap<i64, usize>,
    /// Code object for every distinct compilation identity.
    by_key: HashMap<CompileKey, i64>,
    /// Root tokens keeping every registered code object alive.
    roots: Vec<usize>,
}

static UNITS: LazyLock<Mutex<CodeUnits>> = LazyLock::new(|| {
    Mutex::new(CodeUnits {
        units: Vec::new(),
        by_code: HashMap::new(),
        by_key: HashMap::new(),
        roots: Vec::new(),
    })
});

fn units_lock() -> std::sync::MutexGuard<'static, CodeUnits> {
    UNITS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Body of a dynamically compiled function.
#[derive(Clone)]
enum DynDef {
    Function {
        args: ast::Arguments,
        body: Vec<ast::Stmt>,
    },
    Lambda {
        args: ast::Arguments,
        body: Box<ast::Expr>,
    },
    /// A generator expression body, run by [`genexp_entry`] on a fiber.
    GenExp {
        generators: Vec<ast::Comprehension>,
        element: Box<ast::Expr>,
    },
}

/// A registered dynamic function body plus its call-frame layout.
struct RegisteredDef {
    def: DynDef,
    /// User-visible function name (`<lambda>` for a lambda body).
    name: String,
    /// Defining unit's source file.
    filename: String,
    /// Defining unit's source text, for per-statement line tracking.
    source: Arc<String>,
    /// PEP 750 template literals of the defining unit.
    templates: Arc<Vec<TemplateString>>,
    /// User-visible parameter slots in binder order (positional, `*args`,
    /// keyword-only, `**kwargs`). The binder produces exactly one value per
    /// entry, after the hidden prefix slots.
    slot_names: Vec<String>,
    /// Number of leading slots the binder fills from signature defaults
    /// (identity, globals and the captured environments).
    hidden: usize,
}

/// True when a function body contains a `yield`/`yield from`, either as a
/// statement or in any expression position (`x = yield 1`).
///
/// The scan descends into compound statements but not into nested functions,
/// lambdas or classes: a `yield` there belongs to that nested scope, so it
/// must not turn the enclosing definition into a generator.
fn body_has_yield(stmts: &[ast::Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        ast::Stmt::Expr(s) => expr_has_yield(&s.value),
        ast::Stmt::Assign(s) => expr_has_yield(&s.value) || s.targets.iter().any(expr_has_yield),
        ast::Stmt::AugAssign(s) => expr_has_yield(&s.target) || expr_has_yield(&s.value),
        ast::Stmt::AnnAssign(s) => s.value.as_deref().is_some_and(expr_has_yield),
        ast::Stmt::TypeAlias(s) => expr_has_yield(&s.value),
        ast::Stmt::Return(s) => s.value.as_deref().is_some_and(expr_has_yield),
        ast::Stmt::Delete(s) => s.targets.iter().any(expr_has_yield),
        ast::Stmt::Raise(s) => {
            s.exc.as_deref().is_some_and(expr_has_yield)
                || s.cause.as_deref().is_some_and(expr_has_yield)
        }
        ast::Stmt::Assert(s) => {
            expr_has_yield(&s.test) || s.msg.as_deref().is_some_and(expr_has_yield)
        }
        ast::Stmt::If(s) => {
            expr_has_yield(&s.test) || body_has_yield(&s.body) || body_has_yield(&s.orelse)
        }
        ast::Stmt::While(s) => {
            expr_has_yield(&s.test) || body_has_yield(&s.body) || body_has_yield(&s.orelse)
        }
        ast::Stmt::For(s) => {
            expr_has_yield(&s.iter)
                || expr_has_yield(&s.target)
                || body_has_yield(&s.body)
                || body_has_yield(&s.orelse)
        }
        ast::Stmt::AsyncFor(s) => {
            expr_has_yield(&s.iter)
                || expr_has_yield(&s.target)
                || body_has_yield(&s.body)
                || body_has_yield(&s.orelse)
        }
        ast::Stmt::With(s) => {
            s.items
                .iter()
                .any(|item| expr_has_yield(&item.context_expr))
                || body_has_yield(&s.body)
        }
        ast::Stmt::AsyncWith(s) => {
            s.items
                .iter()
                .any(|item| expr_has_yield(&item.context_expr))
                || body_has_yield(&s.body)
        }
        ast::Stmt::Try(s) => try_parts_have_yield(&s.body, &s.handlers, &s.orelse, &s.finalbody),
        ast::Stmt::TryStar(s) => {
            try_parts_have_yield(&s.body, &s.handlers, &s.orelse, &s.finalbody)
        }
        ast::Stmt::Match(s) => {
            expr_has_yield(&s.subject)
                || s.cases.iter().any(|case| {
                    case.guard.as_deref().is_some_and(expr_has_yield) || body_has_yield(&case.body)
                })
        }
        _ => false,
    })
}

fn try_parts_have_yield(
    body: &[ast::Stmt],
    handlers: &[ast::ExceptHandler],
    orelse: &[ast::Stmt],
    finalbody: &[ast::Stmt],
) -> bool {
    body_has_yield(body)
        || handlers.iter().any(|handler| {
            let ast::ExceptHandler::ExceptHandler(h) = handler;
            body_has_yield(&h.body)
        })
        || body_has_yield(orelse)
        || body_has_yield(finalbody)
}

/// True when `expr` contains a `yield` (or `yield from`) outside a nested
/// scope. Lambdas, comprehensions and generator expressions are nested scopes
/// and are not inspected.
fn expr_has_yield(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Yield(_) | ast::Expr::YieldFrom(_) => true,
        ast::Expr::BoolOp(b) => b.values.iter().any(expr_has_yield),
        ast::Expr::NamedExpr(n) => expr_has_yield(&n.value),
        ast::Expr::BinOp(b) => expr_has_yield(&b.left) || expr_has_yield(&b.right),
        ast::Expr::UnaryOp(u) => expr_has_yield(&u.operand),
        ast::Expr::IfExp(i) => {
            expr_has_yield(&i.test) || expr_has_yield(&i.body) || expr_has_yield(&i.orelse)
        }
        ast::Expr::Dict(d) => {
            d.keys.iter().flatten().any(expr_has_yield) || d.values.iter().any(expr_has_yield)
        }
        ast::Expr::Set(s) => s.elts.iter().any(expr_has_yield),
        ast::Expr::Compare(c) => {
            expr_has_yield(&c.left) || c.comparators.iter().any(expr_has_yield)
        }
        ast::Expr::Call(c) => {
            expr_has_yield(&c.func)
                || c.args.iter().any(expr_has_yield)
                || c.keywords
                    .iter()
                    .any(|keyword| expr_has_yield(&keyword.value))
        }
        ast::Expr::FormattedValue(f) => {
            expr_has_yield(&f.value) || f.format_spec.as_deref().is_some_and(expr_has_yield)
        }
        ast::Expr::JoinedStr(s) => s.values.iter().any(expr_has_yield),
        ast::Expr::Await(a) => expr_has_yield(&a.value),
        ast::Expr::Attribute(a) => expr_has_yield(&a.value),
        ast::Expr::Subscript(s) => expr_has_yield(&s.value) || expr_has_yield(&s.slice),
        ast::Expr::Starred(s) => expr_has_yield(&s.value),
        ast::Expr::List(l) => l.elts.iter().any(expr_has_yield),
        ast::Expr::Tuple(t) => t.elts.iter().any(expr_has_yield),
        ast::Expr::Slice(s) => [s.lower.as_deref(), s.upper.as_deref(), s.step.as_deref()]
            .into_iter()
            .flatten()
            .any(expr_has_yield),
        // Nested scopes and leaf nodes.
        ast::Expr::Lambda(_)
        | ast::Expr::ListComp(_)
        | ast::Expr::SetComp(_)
        | ast::Expr::DictComp(_)
        | ast::Expr::GeneratorExp(_)
        | ast::Expr::Constant(_)
        | ast::Expr::Name(_) => false,
    }
}

/// True when `expr` contains an `await` in the current scope. Lambdas and
/// nested comprehensions form their own scopes and are not inspected.
fn expr_has_await(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Await(_) => true,
        ast::Expr::BoolOp(b) => b.values.iter().any(expr_has_await),
        ast::Expr::NamedExpr(n) => expr_has_await(&n.value),
        ast::Expr::BinOp(b) => expr_has_await(&b.left) || expr_has_await(&b.right),
        ast::Expr::UnaryOp(u) => expr_has_await(&u.operand),
        ast::Expr::IfExp(i) => {
            expr_has_await(&i.test) || expr_has_await(&i.body) || expr_has_await(&i.orelse)
        }
        ast::Expr::Dict(d) => {
            d.keys.iter().flatten().any(expr_has_await) || d.values.iter().any(expr_has_await)
        }
        ast::Expr::Set(s) => s.elts.iter().any(expr_has_await),
        ast::Expr::Compare(c) => {
            expr_has_await(&c.left) || c.comparators.iter().any(expr_has_await)
        }
        ast::Expr::Call(c) => {
            expr_has_await(&c.func)
                || c.args.iter().any(expr_has_await)
                || c.keywords
                    .iter()
                    .any(|keyword| expr_has_await(&keyword.value))
        }
        ast::Expr::FormattedValue(f) => {
            expr_has_await(&f.value) || f.format_spec.as_deref().is_some_and(expr_has_await)
        }
        ast::Expr::JoinedStr(s) => s.values.iter().any(expr_has_await),
        ast::Expr::Attribute(a) => expr_has_await(&a.value),
        ast::Expr::Subscript(s) => expr_has_await(&s.value) || expr_has_await(&s.slice),
        ast::Expr::Starred(s) => expr_has_await(&s.value),
        ast::Expr::List(l) => l.elts.iter().any(expr_has_await),
        ast::Expr::Tuple(t) => t.elts.iter().any(expr_has_await),
        ast::Expr::Slice(s) => [s.lower.as_deref(), s.upper.as_deref(), s.step.as_deref()]
            .into_iter()
            .flatten()
            .any(expr_has_await),
        // Nested scopes and leaf nodes.
        ast::Expr::Lambda(_)
        | ast::Expr::ListComp(_)
        | ast::Expr::SetComp(_)
        | ast::Expr::DictComp(_)
        | ast::Expr::GeneratorExp(_)
        | ast::Expr::Yield(_)
        | ast::Expr::YieldFrom(_)
        | ast::Expr::Constant(_)
        | ast::Expr::Name(_) => false,
    }
}

/// Whether a comprehension's own scope makes it asynchronous: it contains an
/// `await`, or an `async for` in any of its clauses. The outermost iterable is
/// evaluated in the enclosing scope and therefore does not count.
fn comprehension_is_async(generators: &[ast::Comprehension], bodies: &[&ast::Expr]) -> bool {
    for (index, generator) in generators.iter().enumerate() {
        if generator.is_async {
            return true;
        }
        if index > 0 && expr_has_await(&generator.iter) {
            return true;
        }
        if generator.ifs.iter().any(expr_has_await) {
            return true;
        }
    }
    bodies.iter().any(|body| expr_has_await(body))
}

static DEFS: LazyLock<Mutex<Vec<Arc<RegisteredDef>>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn defs_lock() -> std::sync::MutexGuard<'static, Vec<Arc<RegisteredDef>>> {
    DEFS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Control transfer out of a statement list.
#[derive(Clone, Copy, Debug)]
enum Flow {
    Return(i64),
    Break,
    Continue,
    /// An exception is pending in the runtime; the handler stack has not been
    /// inspected yet.
    Raise,
}

type ExecResult = Result<(), Flow>;
type EvalResult = Result<i64, Flow>;

/// Sets the pending exception and returns the matching control signal.
fn raise_tag(kind: ExcKind, message: &str) -> Flow {
    exc::raise_with_message(kind.tag(), message);
    Flow::Raise
}

fn raise_syntax(message: &str) -> Flow {
    raise_tag(ExcKind::SyntaxError, message)
}

fn type_error(message: &str) -> Flow {
    raise_tag(ExcKind::TypeError, message)
}

/// Reports a `SourceError` as the pending exception and returns `None`.
fn report_source_error(error: SourceError) -> i64 {
    let (tag, message) = match error {
        SourceError::Type(message) => (ExcKind::TypeError.tag(), message),
        SourceError::Syntax(message) => (ExcKind::SyntaxError.tag(), message),
    };
    exc::raise_with_message(tag, &message)
}

/// Failure to turn a Python value into source text.
enum SourceError {
    Type(String),
    Syntax(String),
}

// ---------------------------------------------------------------------------
// Root stack
// ---------------------------------------------------------------------------

/// Growable precise-root stack for one evaluator activation.
///
/// Mirrors the interpreter's scratch frame: the buffer is registered with the
/// collector and the used prefix is rescanned. Growing detaches the old
/// registration, allocates a new buffer (Rust allocation never triggers a
/// Hydro collection) and re-registers it.
struct Roots {
    slots: Vec<i64>,
    token: usize,
    used: usize,
}

impl Roots {
    const INITIAL: usize = 32;

    fn new() -> Roots {
        let mut slots = vec![value::NONE; Self::INITIAL];
        let token = abi::hydro_gc_frame_push(slots.as_mut_ptr(), slots.len());
        abi::hydro_gc_frame_used(token, 0);
        Roots {
            slots,
            token,
            used: 0,
        }
    }

    fn push(&mut self, item: i64) {
        if self.used == self.slots.len() {
            self.grow();
        }
        self.slots[self.used] = item;
        self.used += 1;
        abi::hydro_gc_frame_used(self.token, self.used);
    }

    fn mark(&self) -> usize {
        self.used
    }

    fn truncate(&mut self, mark: usize) {
        if mark < self.used {
            self.used = mark;
            abi::hydro_gc_frame_used(self.token, self.used);
        }
    }

    fn grow(&mut self) {
        let capacity = self.slots.len() * 2;
        let mut slots = vec![value::NONE; capacity];
        slots[..self.used].copy_from_slice(&self.slots[..self.used]);
        abi::hydro_gc_frame_resize(self.token, slots.as_mut_ptr(), capacity);
        self.slots = slots;
        abi::hydro_gc_frame_used(self.token, self.used);
    }
}

impl Drop for Roots {
    fn drop(&mut self) {
        if self.token != 0 {
            abi::hydro_gc_frame_pop(self.token);
        }
    }
}

// ---------------------------------------------------------------------------
// Namespace helpers
// ---------------------------------------------------------------------------

fn dict_lookup(dict: i64, name: &str) -> Option<i64> {
    value::as_dict(dict)?
        .iter()
        .find_map(|(key, item)| (value::as_str(*key) == Some(name)).then_some(*item))
}

/// A shallow copy of `dict` as a fresh runtime dict.
///
/// Used where CPython hands out a frame-local snapshot instead of the live
/// mapping: writes to the copy must not change the evaluator's namespaces.
fn snapshot_dict(dict: i64) -> i64 {
    let pairs = value::as_dict(dict)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default();
    value::dict_new(pairs)
}

fn dict_set_str(dict: i64, roots: &mut Roots, name: &str, item: i64) -> i64 {
    let key = value::str_alloc(name.to_string());
    roots.push(key);
    roots.push(item);
    container::dict_set(dict, key, item)
}

/// The builtin a callable value denotes, whether it is the canonical `Builtin`
/// singleton or the `builtins` module's `Native` function wrapper (name lookup
/// through the module produces the latter).
fn builtin_of_callable(function: i64) -> Option<Builtin> {
    let function = value::as_function(function)?;
    match &function.body {
        value::FunctionBody::Builtin(builtin) => Some(*builtin),
        value::FunctionBody::Native { module, name } if *module == "builtins" => {
            Builtin::from_name(name)
        }
        _ => None,
    }
}

/// Whether `value` can serve as an `exec`/`eval` namespace mapping.
///
/// CPython requires a `dict` (or subclass) for the globals argument and any
/// mapping for locals; the runtime treats the dict family uniformly, including
/// `defaultdict` and user `dict` subclasses (whose `__missing__` and
/// `__setitem__` hooks are honoured by the helpers below).
fn is_namespace_mapping(candidate: i64) -> bool {
    value::as_dict(candidate).is_some()
        || value::as_defaultdict(candidate).is_some()
        || value::as_instance(candidate)
            .is_some_and(|state| value::is_native_dict_subclass(state.class))
}

/// Reads `name` from one of the mapping namespaces `exec`/`eval` accept,
/// invoking a `dict` subclass's `__missing__` exactly like CPython's item
/// lookup. `None` means the name is absent (or the hook raised).
fn namespace_lookup(namespace: i64, name: &str) -> Option<i64> {
    if let Some(item) = namespace_entry(namespace, name) {
        return Some(item);
    }
    let class = value::as_instance(namespace)?.class;
    if !value::is_native_dict_subclass(class) {
        return None;
    }
    let Some(value::ClassEntry::Method(_, function)) = value::class_lookup(class, "__missing__")
    else {
        return None;
    };
    // A native mapping hook (`defaultdict.__missing__`) is served by the
    // container paths; only a Python-level hook is callable here.
    if value::is_native_dict_method(function) {
        return None;
    }
    let key = value::str_alloc(name.to_string());
    let roots = heap::root_values(std::slice::from_ref(&key));
    let args = [key];
    let result = methods::call(
        namespace,
        b"__missing__".as_ptr(),
        11,
        args.len(),
        args.as_ptr(),
    );
    heap::release_roots(roots);
    (!exc::pending()).then_some(result)
}

/// Storage-only lookup: never invokes `__missing__`. Used for frame setup
/// (`__builtins__` and `__name__`), matching CPython's `PyDict_GetItem`
/// there, so a lookup miss cannot run the mapping's Python hooks.
fn namespace_entry(namespace: i64, name: &str) -> Option<i64> {
    value::mapping_pairs(namespace)?
        .iter()
        .find_map(|(key, item)| (value::as_str(*key) == Some(name)).then_some(*item))
}

/// Writes `key -> item` into a namespace mapping without allocating the key.
///
/// A `dict` subclass that overrides `__setitem__` is called through its method;
/// otherwise the value lands in the mapping's own storage, matching
/// CPython's `STORE_NAME` behaviour.
fn namespace_insert(namespace: i64, key: i64, item: i64) -> bool {
    if value::as_dict(namespace).is_some() {
        container::dict_set(namespace, key, item);
        return true;
    }
    let Some(class) = value::as_instance(namespace).map(|state| state.class) else {
        return false;
    };
    if let Some(value::ClassEntry::Method(_, function)) = value::class_lookup(class, "__setitem__")
    {
        if !value::is_native_dict_method(function) {
            let args = [key, item];
            let _ = methods::call(
                namespace,
                b"__setitem__".as_ptr(),
                11,
                args.len(),
                args.as_ptr(),
            );
            return !exc::pending();
        }
    }
    if !value::is_native_dict_subclass(class) {
        return false;
    }
    let Some(storage) = value::native_dict_data(namespace, true) else {
        return false;
    };
    container::dict_set(storage, key, item);
    true
}

/// Writes `name -> item` into `namespace`, rooting the fresh key.
fn namespace_set(namespace: i64, roots: &mut Roots, name: &str, item: i64) -> bool {
    let key = value::str_alloc(name.to_string());
    roots.push(key);
    roots.push(item);
    namespace_insert(namespace, key, item)
}

/// The builtins namespace a dynamic frame resolves missing builtin names in:
/// `globals["__builtins__"]` when present (a dict or a module), else the
/// process-wide builtins module (`NONE` marks that fallback).
fn builtins_namespace(globals_ns: i64) -> i64 {
    let Some(item) = namespace_entry(globals_ns, "__builtins__") else {
        return value::NONE;
    };
    if item == value::NONE {
        return value::NONE;
    }
    if is_namespace_mapping(item) {
        return item;
    }
    if let Some(module) = value::as_module(item) {
        let name = module.name().to_string();
        if !name.is_empty() {
            return modules::module_dict(&name);
        }
    }
    value::NONE
}

/// Installs the builtins namespace CPython puts in a fresh `exec`/`eval`
/// globals mapping: the builtins module's dictionary.
fn inject_builtins(globals_ns: i64) {
    if namespace_entry(globals_ns, "__builtins__").is_some() {
        return;
    }
    let builtins = modules::module_dict("builtins");
    let key = value::str_alloc("__builtins__".to_string());
    let roots = heap::root_values(&[key, builtins]);
    namespace_insert(globals_ns, key, builtins);
    heap::release_roots(roots);
}

/// Encodes a small Rust integer as a tagged runtime integer.
fn int_value(n: i64) -> i64 {
    value::encode_int(n).unwrap_or_else(|| value::bigint_new(BigInt::from(n)))
}

/// Runtime integer for a decimal literal of arbitrary size.
fn integer_literal(text: &str) -> i64 {
    match text.parse::<i64>() {
        Ok(n) => ops::int_result(n),
        Err(_) => match BigInt::parse_bytes(text.as_bytes(), 10) {
            Some(n) => value::bigint_new(n),
            None => value::NONE,
        },
    }
}

fn line_of_offset(source: &str, offset: rustpython_parser::text_size::TextSize) -> usize {
    let mut offset = (u32::from(offset) as usize).min(source.len());
    while offset > 0 && !source.is_char_boundary(offset) {
        offset -= 1;
    }
    1 + source[..offset].matches('\n').count()
}

fn line_start_of(source: &str, offset: usize) -> usize {
    let offset = offset.min(source.len());
    source[..offset].rfind('\n').map_or(0, |index| index + 1)
}

fn byte_offset(range_start: rustpython_parser::text_size::TextSize) -> usize {
    u32::from(range_start) as usize
}

/// Position of a bare `*` in a parameter list: a stand-alone star token
/// immediately followed by a comma. `**kwargs` is a single `DoubleStar` token,
/// and a starred annotation is followed by its operand, so this only matches
/// CPython's bare-keyword-only marker.
fn bare_star_position(source: &str, start: usize, end: usize) -> Option<usize> {
    let slice = source.get(start..end)?;
    let mut star: Option<usize> = None;
    for token in lex_starts_at(slice, Mode::Module, TextSize::default()) {
        let Ok((token, range)) = token else {
            break;
        };
        let offset = u32::from(range.start()) as usize;
        match token {
            Tok::Star => star = Some(offset),
            Tok::Comma => {
                if let Some(star) = star.take() {
                    return Some(start + star);
                }
            }
            _ => star = None,
        }
    }
    None
}

/// Line (1-based) and column (1-based) of a byte offset in `source`.
fn line_column_of(source: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(source.len());
    let start = line_start_of(source, offset);
    (
        line_of_offset(
            source,
            rustpython_parser::text_size::TextSize::new(offset as u32),
        ),
        offset - start + 1,
    )
}

// ---------------------------------------------------------------------------
// Source validation
// ---------------------------------------------------------------------------
//
// The workspace parser deliberately accepts several syntactically invalid
// programs (CPython's grammar checks assignment contexts while building the
// AST; this parser's `set_context` only rewrites what it can). `compile`,
// `exec` and `eval` therefore run the same checks the CPython compiler does
// after parsing: assignment/delete/augmented-assignment targets, `with`/`for`
// targets, `break`/`continue`/`return` placement, `except*` restrictions and
// the declaration rules an AST walk can decide. Parse errors are translated
// to CPython's messages (including `IndentationError` classification) so the
// stdlib's syntax tests observe the documented text.

/// A rejected source position, mirroring the members CPython attaches to a
/// `SyntaxError` (`filename` is supplied when the exception is built).
#[derive(Debug)]
struct Issue {
    tag: u32,
    message: String,
    line: usize,
    offset: Option<usize>,
    end_line: Option<usize>,
    end_offset: Option<usize>,
    /// Source line CPython exposes as `SyntaxError.text`.
    text: Option<String>,
    /// The parser stopped at the end of the source, so
    /// `PyCF_ALLOW_INCOMPLETE_INPUT` classifies the failure as incomplete
    /// input rather than a syntax error.
    incomplete: bool,
}

impl Issue {
    fn syntax(message: impl Into<String>) -> Issue {
        Issue {
            tag: ExcKind::SyntaxError.tag(),
            message: message.into(),
            line: 1,
            offset: None,
            end_line: None,
            end_offset: None,
            text: None,
            incomplete: false,
        }
    }

    fn indentation(message: impl Into<String>) -> Issue {
        Issue {
            tag: ExcKind::IndentationError.tag(),
            ..Issue::syntax(message)
        }
    }

    /// Fills the source position from an AST node range.
    fn at(mut self, source: &str, range: TextRange) -> Issue {
        let start = byte_offset(range.start());
        let end = byte_offset(range.end());
        let (line, offset) = line_column_of(source, start);
        let (end_line, end_column) = line_column_of(source, end);
        self.line = line;
        self.offset = Some(offset);
        self.end_line = Some(end_line);
        self.end_offset = Some(end_column);
        self.text = source_line_text(source, line);
        self
    }
}

/// The physical line CPython stores in `SyntaxError.text` (newline included).
fn source_line_text(source: &str, line: usize) -> Option<String> {
    let line = source.lines().nth(line.checked_sub(1)?)?;
    let mut text = line.to_string();
    text.push('\n');
    Some(text)
}

/// Scope kinds an AST walk distinguishes for declaration checks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Module,
    Function,
    Class,
}

/// Declaration bookkeeping for one lexical scope.
struct Scope {
    kind: ScopeKind,
    params: HashSet<String>,
    /// Names bound anywhere in this scope (parameters included). Used to
    /// resolve `nonlocal` in nested functions.
    bindings: HashSet<String>,
    /// Bindings of enclosing function scopes, innermost last. Class scopes do
    /// not contribute (CPython closures skip them).
    enclosing: Vec<HashSet<String>>,
    globals: HashSet<String>,
    nonlocals: HashSet<String>,
    used: HashSet<String>,
    assigned: HashSet<String>,
    /// Class name prefix for private-name mangling (`__x` -> `_A__x`).
    mangle: Option<String>,
    /// Iteration-variable names of enclosing comprehension scopes, outermost
    /// first. Assignment expressions inside a comprehension may not rebind any
    /// of them.
    comprehension_iterations: Vec<HashSet<String>>,
    /// This scope is a comprehension evaluated directly in a class body (or
    /// nested in one): assignment expressions inside it are illegal.
    class_comprehension: bool,
}

impl Scope {
    fn new(
        kind: ScopeKind,
        params: HashSet<String>,
        bindings: HashSet<String>,
        parent: Option<&Scope>,
    ) -> Scope {
        let mut enclosing = parent
            .map(|scope| scope.enclosing.clone())
            .unwrap_or_default();
        if let Some(parent) = parent {
            if parent.kind == ScopeKind::Function {
                enclosing.push(parent.bindings.clone());
            }
        }
        Scope {
            kind,
            params,
            bindings,
            enclosing,
            globals: HashSet::new(),
            nonlocals: HashSet::new(),
            used: HashSet::new(),
            assigned: HashSet::new(),
            mangle: parent.and_then(|parent| parent.mangle.clone()),
            comprehension_iterations: parent
                .map(|parent| parent.comprehension_iterations.clone())
                .unwrap_or_default(),
            class_comprehension: parent.is_some_and(|parent| parent.class_comprehension),
        }
    }
}

/// Name-mangling prefix of a class body (`A` -> `A`, `_B` -> `B`).
fn class_mangle_prefix(name: &str) -> Option<String> {
    let trimmed = name.trim_start_matches('_');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Applies Python's private-name mangling inside a class body.
fn mangle_private<'a>(name: &'a str, prefix: Option<&str>) -> std::borrow::Cow<'a, str> {
    if let Some(prefix) = prefix {
        // `_Py_Mangle` never mangles dotted import names.
        if name.starts_with("__") && !name.ends_with("__") && !name.contains('.') {
            return std::borrow::Cow::Owned(format!("_{prefix}{name}"));
        }
    }
    std::borrow::Cow::Borrowed(name)
}

/// Kind of comprehension scope, used for the `'yield' inside ...` message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ComprehensionKind {
    List,
    Set,
    Dict,
    Generator,
}

impl ComprehensionKind {
    fn yield_message(self) -> &'static str {
        match self {
            ComprehensionKind::List => "'yield' inside list comprehension",
            ComprehensionKind::Set => "'yield' inside set comprehension",
            ComprehensionKind::Dict => "'yield' inside dict comprehension",
            ComprehensionKind::Generator => "'yield' inside generator expression",
        }
    }
}

/// A construct in whose scope `await` is rejected with a specific message.
#[derive(Clone, Copy)]
enum AwaitRestriction {
    TypeAlias,
    TypeVarBound,
    TypeVarDefault,
    TypeVarTupleDefault,
    ParamSpecDefault,
}

impl AwaitRestriction {
    fn message(self) -> &'static str {
        match self {
            AwaitRestriction::TypeAlias => "await expression cannot be used within a type alias",
            AwaitRestriction::TypeVarBound => {
                "await expression cannot be used within a TypeVar bound"
            }
            AwaitRestriction::TypeVarDefault => {
                "await expression cannot be used within a TypeVar default"
            }
            AwaitRestriction::TypeVarTupleDefault => {
                "await expression cannot be used within a TypeVarTuple default"
            }
            AwaitRestriction::ParamSpecDefault => {
                "await expression cannot be used within a ParamSpec default"
            }
        }
    }
}

/// Control-flow and coroutine context of the statement being validated.
#[derive(Clone, Copy)]
struct WalkContext {
    in_loop: bool,
    in_function: bool,
    /// The current function definition is an `async def` (lambdas never are).
    in_async_function: bool,
    in_except_star: bool,
    /// The current function is an async generator, so `return` may not carry a
    /// value.
    in_async_generator: bool,
    /// `await`, `async for`, `async with` and asynchronous comprehensions are
    /// legal in this scope (an async function body, or module-level code with
    /// `PyCF_ALLOW_TOP_LEVEL_AWAIT`).
    async_context: bool,
    comprehension: Option<ComprehensionKind>,
    /// The nearest type alias / type parameter scope, whose `await` error
    /// message names the construct.
    await_restriction: Option<AwaitRestriction>,
}

impl WalkContext {
    const MODULE: WalkContext = WalkContext {
        in_loop: false,
        in_function: false,
        in_async_function: false,
        in_except_star: false,
        in_async_generator: false,
        async_context: false,
        comprehension: None,
        await_restriction: None,
    };

    fn module(allow_top_level_await: bool) -> WalkContext {
        WalkContext {
            async_context: allow_top_level_await,
            ..WalkContext::MODULE
        }
    }

    fn function(is_async: bool, is_async_generator: bool) -> WalkContext {
        WalkContext {
            in_function: true,
            in_async_function: is_async,
            in_async_generator: is_async_generator,
            async_context: is_async,
            ..WalkContext::MODULE
        }
    }

    /// A class body is a new, non-function, non-loop context. It never permits
    /// `await` or `async for`, even inside an async function.
    const CLASS: WalkContext = WalkContext::MODULE;

    fn restricted(restriction: AwaitRestriction) -> WalkContext {
        WalkContext {
            await_restriction: Some(restriction),
            ..WalkContext::MODULE
        }
    }

    fn comprehension_scope(self, kind: ComprehensionKind) -> WalkContext {
        WalkContext {
            comprehension: Some(kind),
            // A generator expression is an asynchronous generator wherever it
            // appears; other comprehensions stay in the enclosing async-ness.
            async_context: self.async_context || kind == ComprehensionKind::Generator,
            ..self
        }
    }
}

/// How an expression is being bound.
#[derive(Clone, Copy)]
enum TargetUse {
    Assign,
    AugAssign,
    Delete,
    For,
    With,
}

/// What kind of expression CPython names in an "cannot assign/delete to ..."
/// message, and whether it allows the "here. Maybe you meant ..." suffix.
fn target_kind(expr: &ast::Expr) -> (&'static str, bool) {
    match expr {
        ast::Expr::BoolOp(_) | ast::Expr::BinOp(_) | ast::Expr::UnaryOp(_) => ("expression", true),
        ast::Expr::NamedExpr(_) => ("named expression", false),
        ast::Expr::Lambda(_) => ("lambda", false),
        ast::Expr::IfExp(_) => ("conditional expression", false),
        ast::Expr::Dict(_) => ("dict literal", true),
        ast::Expr::Set(_) => ("set display", true),
        ast::Expr::ListComp(_) => ("list comprehension", true),
        ast::Expr::SetComp(_) => ("set comprehension", true),
        ast::Expr::DictComp(_) => ("dict comprehension", true),
        ast::Expr::GeneratorExp(_) => ("generator expression", false),
        ast::Expr::Await(_) => ("await expression", true),
        ast::Expr::Yield(_) | ast::Expr::YieldFrom(_) => ("yield expression", false),
        ast::Expr::Compare(_) => ("comparison", false),
        ast::Expr::Call(_) => ("function call", true),
        ast::Expr::FormattedValue(_) | ast::Expr::JoinedStr(_) => ("f-string expression", true),
        ast::Expr::Constant(_) => ("literal", true),
        ast::Expr::Attribute(_) => ("attribute", false),
        ast::Expr::Subscript(_) => ("subscript", false),
        ast::Expr::Starred(_) => ("starred expression", false),
        ast::Expr::Name(_) => ("name", false),
        ast::Expr::List(_) => ("list", true),
        ast::Expr::Tuple(_) => ("tuple", true),
        ast::Expr::Slice(_) => ("slice", true),
    }
}

/// CPython's spelling for the constants that cannot be assignment targets.
fn constant_target_name(value: &ast::Constant) -> Option<&'static str> {
    match value {
        ast::Constant::None => Some("None"),
        ast::Constant::Bool(true) => Some("True"),
        ast::Constant::Bool(false) => Some("False"),
        ast::Constant::Ellipsis => Some("ellipsis"),
        _ => None,
    }
}

/// Special name bindings that CPython rejects.
fn special_name(name: &str) -> Option<&'static str> {
    match name {
        "None" => Some("None"),
        "True" => Some("True"),
        "False" => Some("False"),
        "__debug__" => Some("__debug__"),
        _ => None,
    }
}

/// Collects the names a target binds (without crossing attribute/subscript).
fn collect_target_names(target: &ast::Expr, out: &mut HashSet<String>) {
    match target {
        ast::Expr::Name(name) => {
            out.insert(name.id.to_string());
        }
        ast::Expr::Tuple(tuple) => {
            for element in &tuple.elts {
                collect_target_names(element, out);
            }
        }
        ast::Expr::List(list) => {
            for element in &list.elts {
                collect_target_names(element, out);
            }
        }
        ast::Expr::Starred(starred) => collect_target_names(&starred.value, out),
        _ => {}
    }
}

/// Collects every assignment-expression target name in `expr`.
///
/// With `stop_at_scopes`, lambdas and nested comprehensions are not descended
/// into (they form their own scopes); the iterable-expression check descends
/// everywhere because CPython applies the flag to the whole subtree.
fn collect_named_expressions(
    expr: &ast::Expr,
    stop_at_scopes: bool,
    out: &mut Vec<(String, TextRange)>,
) {
    match expr {
        ast::Expr::NamedExpr(named) => {
            if let ast::Expr::Name(name) = named.target.as_ref() {
                out.push((name.id.to_string(), named.range));
            }
            collect_named_expressions(&named.value, stop_at_scopes, out);
            collect_named_expressions(&named.target, stop_at_scopes, out);
        }
        ast::Expr::BoolOp(expr) => {
            for value in &expr.values {
                collect_named_expressions(value, stop_at_scopes, out);
            }
        }
        ast::Expr::BinOp(expr) => {
            collect_named_expressions(&expr.left, stop_at_scopes, out);
            collect_named_expressions(&expr.right, stop_at_scopes, out);
        }
        ast::Expr::UnaryOp(expr) => collect_named_expressions(&expr.operand, stop_at_scopes, out),
        ast::Expr::Lambda(expr) => {
            if !stop_at_scopes {
                collect_named_expressions(&expr.body, stop_at_scopes, out);
            }
        }
        ast::Expr::IfExp(expr) => {
            collect_named_expressions(&expr.test, stop_at_scopes, out);
            collect_named_expressions(&expr.body, stop_at_scopes, out);
            collect_named_expressions(&expr.orelse, stop_at_scopes, out);
        }
        ast::Expr::Dict(expr) => {
            for key in expr.keys.iter().flatten() {
                collect_named_expressions(key, stop_at_scopes, out);
            }
            for value in &expr.values {
                collect_named_expressions(value, stop_at_scopes, out);
            }
        }
        ast::Expr::Set(expr) => {
            for element in &expr.elts {
                collect_named_expressions(element, stop_at_scopes, out);
            }
        }
        ast::Expr::ListComp(expr) => {
            if !stop_at_scopes {
                collect_comprehension_expressions(
                    &expr.generators,
                    &[&expr.elt],
                    stop_at_scopes,
                    out,
                );
            }
        }
        ast::Expr::SetComp(expr) => {
            if !stop_at_scopes {
                collect_comprehension_expressions(
                    &expr.generators,
                    &[&expr.elt],
                    stop_at_scopes,
                    out,
                );
            }
        }
        ast::Expr::DictComp(expr) => {
            if !stop_at_scopes {
                collect_comprehension_expressions(
                    &expr.generators,
                    &[&expr.key, &expr.value],
                    stop_at_scopes,
                    out,
                );
            }
        }
        ast::Expr::GeneratorExp(expr) => {
            if !stop_at_scopes {
                collect_comprehension_expressions(
                    &expr.generators,
                    &[&expr.elt],
                    stop_at_scopes,
                    out,
                );
            }
        }
        ast::Expr::Await(expr) => collect_named_expressions(&expr.value, stop_at_scopes, out),
        ast::Expr::Yield(expr) => {
            if let Some(value) = &expr.value {
                collect_named_expressions(value, stop_at_scopes, out);
            }
        }
        ast::Expr::YieldFrom(expr) => collect_named_expressions(&expr.value, stop_at_scopes, out),
        ast::Expr::Compare(expr) => {
            collect_named_expressions(&expr.left, stop_at_scopes, out);
            for comparator in &expr.comparators {
                collect_named_expressions(comparator, stop_at_scopes, out);
            }
        }
        ast::Expr::Call(expr) => {
            collect_named_expressions(&expr.func, stop_at_scopes, out);
            for arg in &expr.args {
                collect_named_expressions(arg, stop_at_scopes, out);
            }
            for keyword in &expr.keywords {
                collect_named_expressions(&keyword.value, stop_at_scopes, out);
            }
        }
        ast::Expr::FormattedValue(expr) => {
            collect_named_expressions(&expr.value, stop_at_scopes, out);
            if let Some(spec) = &expr.format_spec {
                collect_named_expressions(spec, stop_at_scopes, out);
            }
        }
        ast::Expr::JoinedStr(expr) => {
            for value in &expr.values {
                collect_named_expressions(value, stop_at_scopes, out);
            }
        }
        ast::Expr::Attribute(expr) => collect_named_expressions(&expr.value, stop_at_scopes, out),
        ast::Expr::Subscript(expr) => {
            collect_named_expressions(&expr.value, stop_at_scopes, out);
            collect_named_expressions(&expr.slice, stop_at_scopes, out);
        }
        ast::Expr::Starred(expr) => collect_named_expressions(&expr.value, stop_at_scopes, out),
        ast::Expr::List(expr) => {
            for element in &expr.elts {
                collect_named_expressions(element, stop_at_scopes, out);
            }
        }
        ast::Expr::Tuple(expr) => {
            for element in &expr.elts {
                collect_named_expressions(element, stop_at_scopes, out);
            }
        }
        ast::Expr::Slice(expr) => {
            for bound in [&expr.lower, &expr.upper, &expr.step].into_iter().flatten() {
                collect_named_expressions(bound, stop_at_scopes, out);
            }
        }
        ast::Expr::Constant(_) | ast::Expr::Name(_) => {}
    }
}

fn collect_comprehension_expressions(
    generators: &[ast::Comprehension],
    bodies: &[&ast::Expr],
    stop_at_scopes: bool,
    out: &mut Vec<(String, TextRange)>,
) {
    for generator in generators {
        collect_named_expressions(&generator.iter, stop_at_scopes, out);
        for condition in &generator.ifs {
            collect_named_expressions(condition, stop_at_scopes, out);
        }
    }
    for body in bodies {
        collect_named_expressions(body, stop_at_scopes, out);
    }
}

/// CPython's `check_is_arg`: true unless `expr` is a constant other than the
/// named singletons (`None`, `True`, `False`, `...`) or a tuple of constants.
fn identity_check_argument(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Tuple(tuple) => !tuple
            .elts
            .iter()
            .all(|element| matches!(element, ast::Expr::Constant(_))),
        ast::Expr::Constant(constant) => matches!(
            &constant.value,
            ast::Constant::None | ast::Constant::Bool(_) | ast::Constant::Ellipsis
        ),
        _ => true,
    }
}

/// CPython's `infer_type(...)->tp_name` for the constant operand of `is`.
fn identity_literal_type(expr: &ast::Expr) -> &'static str {
    match expr {
        ast::Expr::Tuple(_) => "tuple",
        ast::Expr::Constant(constant) => match &constant.value {
            ast::Constant::Str(_) => "str",
            ast::Constant::Bytes(_) => "bytes",
            ast::Constant::Int(_) => "int",
            ast::Constant::Float(_) => "float",
            ast::Constant::Complex { .. } => "complex",
            ast::Constant::Bool(_) => "bool",
            ast::Constant::None => "NoneType",
            ast::Constant::Ellipsis => "ellipsis",
            ast::Constant::Tuple(_) => "tuple",
        },
        _ => "object",
    }
}

/// Names bound by an import alias (`import a.b` binds `a`).
fn alias_binding(alias: &ast::Alias) -> String {
    match &alias.asname {
        Some(name) => name.to_string(),
        None => alias
            .name
            .as_str()
            .split('.')
            .next()
            .unwrap_or(alias.name.as_str())
            .to_string(),
    }
}

/// Whether a `def` parameter list binds `name`.
fn argument_names(args: &ast::Arguments) -> HashSet<String> {
    let mut names = HashSet::new();
    for arg in args
        .posonlyargs
        .iter()
        .chain(args.args.iter())
        .chain(args.kwonlyargs.iter())
    {
        names.insert(arg.def.arg.to_string());
    }
    if let Some(vararg) = &args.vararg {
        names.insert(vararg.arg.to_string());
    }
    if let Some(kwarg) = &args.kwarg {
        names.insert(kwarg.arg.to_string());
    }
    names
}

/// Names bound anywhere in a function body (nested scopes excluded). Used to
/// resolve `nonlocal` declarations.
fn collect_bindings(body: &[ast::Stmt]) -> HashSet<String> {
    let mut names = HashSet::new();
    collect_bindings_into(body, &mut names);
    names
}

fn collect_bindings_into(body: &[ast::Stmt], names: &mut HashSet<String>) {
    for statement in body {
        match statement {
            ast::Stmt::FunctionDef(def) => {
                names.insert(def.name.to_string());
            }
            ast::Stmt::AsyncFunctionDef(def) => {
                names.insert(def.name.to_string());
            }
            ast::Stmt::ClassDef(def) => {
                names.insert(def.name.to_string());
            }
            ast::Stmt::Assign(assign) => {
                for target in &assign.targets {
                    collect_target_names(target, names);
                }
            }
            ast::Stmt::AugAssign(assign) => collect_target_names(&assign.target, names),
            ast::Stmt::AnnAssign(assign) => collect_target_names(&assign.target, names),
            ast::Stmt::For(loop_stmt) => {
                collect_target_names(&loop_stmt.target, names);
                collect_bindings_into(&loop_stmt.body, names);
                collect_bindings_into(&loop_stmt.orelse, names);
            }
            ast::Stmt::AsyncFor(loop_stmt) => {
                collect_target_names(&loop_stmt.target, names);
                collect_bindings_into(&loop_stmt.body, names);
                collect_bindings_into(&loop_stmt.orelse, names);
            }
            ast::Stmt::While(while_stmt) => {
                collect_bindings_into(&while_stmt.body, names);
                collect_bindings_into(&while_stmt.orelse, names);
            }
            ast::Stmt::If(if_stmt) => {
                collect_bindings_into(&if_stmt.body, names);
                collect_bindings_into(&if_stmt.orelse, names);
            }
            ast::Stmt::With(with_stmt) => {
                for item in &with_stmt.items {
                    if let Some(target) = &item.optional_vars {
                        collect_target_names(target, names);
                    }
                }
                collect_bindings_into(&with_stmt.body, names);
            }
            ast::Stmt::AsyncWith(with_stmt) => {
                for item in &with_stmt.items {
                    if let Some(target) = &item.optional_vars {
                        collect_target_names(target, names);
                    }
                }
                collect_bindings_into(&with_stmt.body, names);
            }
            ast::Stmt::Try(try_stmt) => {
                collect_bindings_into(&try_stmt.body, names);
                collect_bindings_into(&try_stmt.orelse, names);
                collect_bindings_into(&try_stmt.finalbody, names);
                collect_handler_bindings(&try_stmt.handlers, names);
            }
            ast::Stmt::TryStar(try_stmt) => {
                collect_bindings_into(&try_stmt.body, names);
                collect_bindings_into(&try_stmt.orelse, names);
                collect_bindings_into(&try_stmt.finalbody, names);
                collect_handler_bindings(&try_stmt.handlers, names);
            }
            ast::Stmt::Match(match_stmt) => {
                for case in &match_stmt.cases {
                    collect_bindings_into(&case.body, names);
                }
            }
            ast::Stmt::Import(import) => {
                for alias in &import.names {
                    names.insert(alias_binding(alias));
                }
            }
            ast::Stmt::ImportFrom(import) => {
                for alias in &import.names {
                    names.insert(alias_binding(alias));
                }
            }
            ast::Stmt::Delete(delete) => {
                for target in &delete.targets {
                    collect_target_names(target, names);
                }
            }
            ast::Stmt::TypeAlias(alias) => {
                if let ast::Expr::Name(name) = alias.name.as_ref() {
                    names.insert(name.id.to_string());
                }
            }
            _ => {}
        }
    }
}

fn collect_handler_bindings(handlers: &[ast::ExceptHandler], names: &mut HashSet<String>) {
    for handler in handlers {
        let ast::ExceptHandler::ExceptHandler(handler) = handler;
        if let Some(name) = &handler.name {
            names.insert(name.to_string());
        }
        collect_bindings_into(&handler.body, names);
    }
}

/// The parts of a `def`/`async def` needed by the validator.
struct FunctionHead<'a> {
    name: &'a ast::Identifier,
    range: TextRange,
    is_async: bool,
    type_params: &'a [ast::TypeParam],
    args: &'a ast::Arguments,
    body: &'a [ast::Stmt],
    decorators: &'a [ast::Expr],
    returns: Option<&'a ast::Expr>,
}

/// The parts of a `try`/`try*` needed by the validator.
struct TryParts<'a> {
    body: &'a [ast::Stmt],
    handlers: &'a [ast::ExceptHandler],
    orelse: &'a [ast::Stmt],
    finalbody: &'a [ast::Stmt],
    except_star: bool,
}

/// AST validation over one parsed module.
struct Validator<'a> {
    source: &'a str,
    /// `compile()` filename, used as the origin of emitted warnings.
    filename: &'a str,
    /// `PyCF_ALLOW_TOP_LEVEL_AWAIT` makes module-level code an async scope.
    allow_top_level_await: bool,
    /// PEP 696 defaults stripped from the AST before parsing.
    type_param_defaults: &'a TypeParamDefaults,
}

impl<'a> Validator<'a> {
    fn validate(&self, module: &ast::Mod) -> Result<(), Issue> {
        let context = WalkContext::module(self.allow_top_level_await);
        match module {
            ast::Mod::Module(module) => {
                let bindings = collect_bindings(&module.body);
                let mut scope = Scope::new(ScopeKind::Module, HashSet::new(), bindings, None);
                self.visit_body(&module.body, context, &mut scope)
            }
            ast::Mod::Interactive(module) => {
                let bindings = collect_bindings(&module.body);
                let mut scope = Scope::new(ScopeKind::Module, HashSet::new(), bindings, None);
                self.visit_body(&module.body, context, &mut scope)
            }
            ast::Mod::Expression(expression) => {
                let mut scope = Scope::new(ScopeKind::Module, HashSet::new(), HashSet::new(), None);
                self.visit_expr(&expression.body, context, &mut scope)
            }
            _ => Ok(()),
        }
    }

    fn issue_at(&self, message: impl Into<String>, range: TextRange) -> Issue {
        Issue::syntax(message).at(self.source, range)
    }

    /// Emits a `SyntaxWarning` at `range` through the warnings machinery, so
    /// filters and `catch_warnings` observe it. A filter that turns the warning
    /// into an error produces the `SyntaxError` CPython raises instead.
    fn warn_at(&self, message: &str, range: TextRange) -> Result<(), Issue> {
        let line = line_column_of(self.source, byte_offset(range.start())).0;
        match emit_syntax_warning(self.filename, message, line) {
            Some(escalated) => Err(self.issue_at(escalated, range)),
            None => Ok(()),
        }
    }

    fn check_target(
        &self,
        target: &ast::Expr,
        usage: TargetUse,
        top_level: bool,
    ) -> Result<(), Issue> {
        match usage {
            TargetUse::AugAssign => self.check_augmented_target(target),
            TargetUse::Delete => self.check_delete_target(target, true),
            TargetUse::Assign => self.check_assign_target(target, top_level),
            TargetUse::For | TargetUse::With => self.check_assign_target(target, false),
        }
    }

    fn check_augmented_target(&self, target: &ast::Expr) -> Result<(), Issue> {
        match target {
            ast::Expr::Name(name) => {
                if let Some(special) = special_name(name.id.as_str()) {
                    return Err(self.issue_at(format!("cannot assign to {special}"), name.range));
                }
                Ok(())
            }
            ast::Expr::Attribute(_) | ast::Expr::Subscript(_) => Ok(()),
            ast::Expr::Constant(constant) => {
                let kind =
                    constant_target_name(&constant.value).unwrap_or_else(|| target_kind(target).0);
                Err(self.issue_at(
                    format!("'{kind}' is an illegal expression for augmented assignment"),
                    target.range(),
                ))
            }
            _ => {
                let (kind, _) = target_kind(target);
                Err(self.issue_at(
                    format!("'{kind}' is an illegal expression for augmented assignment"),
                    target.range(),
                ))
            }
        }
    }

    fn check_assign_target(&self, target: &ast::Expr, top_level: bool) -> Result<(), Issue> {
        match target {
            ast::Expr::Name(name) => {
                if let Some(special) = special_name(name.id.as_str()) {
                    return Err(self.issue_at(format!("cannot assign to {special}"), name.range));
                }
                Ok(())
            }
            ast::Expr::Attribute(_) | ast::Expr::Subscript(_) => Ok(()),
            ast::Expr::Tuple(tuple) => {
                for element in &tuple.elts {
                    self.check_assign_target(element, false)?;
                }
                Ok(())
            }
            ast::Expr::List(list) => {
                for element in &list.elts {
                    self.check_assign_target(element, false)?;
                }
                Ok(())
            }
            ast::Expr::Starred(starred) => {
                if top_level {
                    return Err(self.issue_at(
                        "starred assignment target must be in a list or tuple",
                        starred.range,
                    ));
                }
                self.check_assign_target(&starred.value, false)
            }
            ast::Expr::Constant(constant) => {
                let message = match constant_target_name(&constant.value) {
                    Some(special) => format!("cannot assign to {special}"),
                    None => {
                        if top_level {
                            "cannot assign to literal here. Maybe you meant '==' instead of '='?"
                                .to_string()
                        } else {
                            "cannot assign to literal".to_string()
                        }
                    }
                };
                Err(self.issue_at(message, constant.range))
            }
            ast::Expr::Yield(_) | ast::Expr::YieldFrom(_) => Err(self.issue_at(
                "assignment to yield expression not possible",
                target.range(),
            )),
            _ => {
                let (kind, suffix) = target_kind(target);
                let message = if top_level && suffix {
                    format!("cannot assign to {kind} here. Maybe you meant '==' instead of '='?")
                } else {
                    format!("cannot assign to {kind}")
                };
                Err(self.issue_at(message, target.range()))
            }
        }
    }

    fn check_delete_target(&self, target: &ast::Expr, top_level: bool) -> Result<(), Issue> {
        match target {
            ast::Expr::Name(name) => {
                if name.id.as_str() == "__debug__" {
                    return Err(self.issue_at("cannot delete __debug__", name.range));
                }
                Ok(())
            }
            ast::Expr::Attribute(_) | ast::Expr::Subscript(_) => Ok(()),
            ast::Expr::Tuple(tuple) => {
                for element in &tuple.elts {
                    self.check_delete_target(element, false)?;
                }
                Ok(())
            }
            ast::Expr::List(list) => {
                for element in &list.elts {
                    self.check_delete_target(element, false)?;
                }
                Ok(())
            }
            ast::Expr::Starred(starred) => {
                if top_level {
                    let start = byte_offset(starred.range.start());
                    let parenthesized = self.source[..start.min(self.source.len())]
                        .trim_end()
                        .ends_with('(');
                    if parenthesized {
                        return Err(
                            self.issue_at("cannot use starred expression here", starred.range)
                        );
                    }
                }
                Err(self.issue_at("cannot delete starred", starred.range))
            }
            ast::Expr::Constant(constant) => {
                let message = match &constant.value {
                    ast::Constant::None => "cannot delete None".to_string(),
                    ast::Constant::Bool(true) => "cannot delete True".to_string(),
                    ast::Constant::Bool(false) => "cannot delete False".to_string(),
                    ast::Constant::Ellipsis => "cannot delete ellipsis".to_string(),
                    _ => "cannot delete literal".to_string(),
                };
                Err(self.issue_at(message, constant.range))
            }
            ast::Expr::Call(call) => Err(self.issue_at("cannot delete function call", call.range)),
            _ => {
                let (kind, _) = target_kind(target);
                Err(self.issue_at(format!("cannot delete {kind}"), target.range()))
            }
        }
    }

    fn visit_body(
        &self,
        body: &[ast::Stmt],
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        for statement in body {
            self.visit_stmt(statement, context, scope)?;
        }
        Ok(())
    }

    fn visit_stmt(
        &self,
        statement: &ast::Stmt,
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        match statement {
            ast::Stmt::FunctionDef(def) => self.visit_function(
                FunctionHead {
                    name: &def.name,
                    range: def.range,
                    is_async: false,
                    type_params: &def.type_params,
                    args: &def.args,
                    body: &def.body,
                    decorators: &def.decorator_list,
                    returns: def.returns.as_deref(),
                },
                context,
                scope,
            ),
            ast::Stmt::AsyncFunctionDef(def) => self.visit_function(
                FunctionHead {
                    name: &def.name,
                    range: def.range,
                    is_async: true,
                    type_params: &def.type_params,
                    args: &def.args,
                    body: &def.body,
                    decorators: &def.decorator_list,
                    returns: def.returns.as_deref(),
                },
                context,
                scope,
            ),
            ast::Stmt::ClassDef(def) => {
                if def.name.as_str() == "__debug__" {
                    return Err(self.issue_at("cannot assign to __debug__", def.range));
                }
                self.visit_type_params(&def.type_params)?;
                for decorator in &def.decorator_list {
                    self.visit_expr(decorator, context, scope)?;
                }
                for base in &def.bases {
                    self.visit_expr(base, context, scope)?;
                }
                for keyword in &def.keywords {
                    self.visit_expr(&keyword.value, context, scope)?;
                }
                scope.assigned.insert(def.name.to_string());
                let bindings = collect_bindings(&def.body);
                let mut class_scope =
                    Scope::new(ScopeKind::Class, HashSet::new(), bindings, Some(scope));
                class_scope.mangle = class_mangle_prefix(def.name.as_str());
                self.visit_body(&def.body, WalkContext::CLASS, &mut class_scope)
            }
            ast::Stmt::Return(ret) => {
                if context.in_except_star {
                    return Err(self.issue_at(
                        "'break', 'continue' and 'return' cannot appear in an except* block",
                        ret.range,
                    ));
                }
                if !context.in_function {
                    return Err(self.issue_at("'return' outside function", ret.range));
                }
                if context.in_async_generator && ret.value.is_some() {
                    return Err(self.issue_at("'return' with value in async generator", ret.range));
                }
                if let Some(value) = &ret.value {
                    self.visit_expr(value, context, scope)?;
                }
                Ok(())
            }
            ast::Stmt::Delete(delete) => {
                for target in &delete.targets {
                    self.check_target(target, TargetUse::Delete, false)?;
                    collect_target_names(target, &mut scope.assigned);
                }
                Ok(())
            }
            ast::Stmt::Assign(assign) => {
                for target in &assign.targets {
                    self.check_target(target, TargetUse::Assign, true)?;
                    collect_target_names(target, &mut scope.assigned);
                }
                self.visit_expr(&assign.value, context, scope)
            }
            ast::Stmt::AugAssign(assign) => {
                self.check_target(&assign.target, TargetUse::AugAssign, true)?;
                collect_target_names(&assign.target, &mut scope.assigned);
                self.visit_expr(&assign.value, context, scope)
            }
            ast::Stmt::AnnAssign(assign) => {
                match assign.target.as_ref() {
                    ast::Expr::Name(name) => {
                        if let Some(special) = special_name(name.id.as_str()) {
                            return Err(
                                self.issue_at(format!("cannot assign to {special}"), name.range)
                            );
                        }
                    }
                    ast::Expr::Attribute(_) | ast::Expr::Subscript(_) => {}
                    _ => {
                        return Err(
                            self.issue_at("illegal target for annotation", assign.target.range())
                        )
                    }
                }
                collect_target_names(&assign.target, &mut scope.assigned);
                self.visit_expr(&assign.annotation, context, scope)?;
                if let Some(value) = &assign.value {
                    self.visit_expr(value, context, scope)?;
                }
                Ok(())
            }
            ast::Stmt::For(loop_stmt) => self.visit_for(
                &loop_stmt.target,
                &loop_stmt.iter,
                &loop_stmt.body,
                &loop_stmt.orelse,
                context,
                scope,
            ),
            ast::Stmt::AsyncFor(loop_stmt) => {
                if !context.async_context {
                    return Err(
                        self.issue_at("'async for' outside async function", loop_stmt.range)
                    );
                }
                self.visit_for(
                    &loop_stmt.target,
                    &loop_stmt.iter,
                    &loop_stmt.body,
                    &loop_stmt.orelse,
                    context,
                    scope,
                )
            }
            ast::Stmt::While(while_stmt) => {
                self.visit_expr(&while_stmt.test, context, scope)?;
                let body_context = WalkContext {
                    in_loop: true,
                    ..context
                };
                self.visit_body(&while_stmt.body, body_context, scope)?;
                self.visit_body(&while_stmt.orelse, context, scope)
            }
            ast::Stmt::If(if_stmt) => {
                self.visit_expr(&if_stmt.test, context, scope)?;
                self.visit_body(&if_stmt.body, context, scope)?;
                self.visit_body(&if_stmt.orelse, context, scope)
            }
            ast::Stmt::With(with_stmt) => {
                self.visit_with(&with_stmt.items, &with_stmt.body, context, scope)
            }
            ast::Stmt::AsyncWith(with_stmt) => {
                if !context.async_context {
                    return Err(
                        self.issue_at("'async with' outside async function", with_stmt.range)
                    );
                }
                self.visit_with(&with_stmt.items, &with_stmt.body, context, scope)
            }
            ast::Stmt::Match(match_stmt) => {
                self.visit_expr(&match_stmt.subject, context, scope)?;
                for case in &match_stmt.cases {
                    if let Some(guard) = &case.guard {
                        self.visit_expr(guard, context, scope)?;
                    }
                    self.visit_body(&case.body, context, scope)?;
                }
                Ok(())
            }
            ast::Stmt::Raise(raise_stmt) => {
                if let Some(exc) = &raise_stmt.exc {
                    self.visit_expr(exc, context, scope)?;
                }
                if let Some(cause) = &raise_stmt.cause {
                    self.visit_expr(cause, context, scope)?;
                }
                Ok(())
            }
            ast::Stmt::Try(try_stmt) => self.visit_try(
                TryParts {
                    body: &try_stmt.body,
                    handlers: &try_stmt.handlers,
                    orelse: &try_stmt.orelse,
                    finalbody: &try_stmt.finalbody,
                    except_star: false,
                },
                context,
                scope,
            ),
            ast::Stmt::TryStar(try_stmt) => self.visit_try(
                TryParts {
                    body: &try_stmt.body,
                    handlers: &try_stmt.handlers,
                    orelse: &try_stmt.orelse,
                    finalbody: &try_stmt.finalbody,
                    except_star: true,
                },
                context,
                scope,
            ),
            ast::Stmt::Assert(assert_stmt) => {
                // A parenthesised test parses as a tuple literal, which is
                // always truthy; CPython warns at compile time. `assert x, m`
                // has the message as a separate field and does not warn.
                if let ast::Expr::Tuple(tuple) = assert_stmt.test.as_ref() {
                    if !tuple.elts.is_empty() {
                        self.warn_at(
                            "assertion is always true, perhaps remove parentheses?",
                            assert_stmt.test.range(),
                        )?;
                    }
                }
                self.visit_expr(&assert_stmt.test, context, scope)?;
                if let Some(message) = &assert_stmt.msg {
                    self.visit_expr(message, context, scope)?;
                }
                Ok(())
            }
            ast::Stmt::Import(import) => {
                for alias in &import.names {
                    scope.assigned.insert(alias_binding(alias));
                }
                Ok(())
            }
            ast::Stmt::ImportFrom(import) => {
                if import.names.iter().any(|alias| alias.name.as_str() == "*")
                    && scope.kind != ScopeKind::Module
                {
                    return Err(
                        self.issue_at("import * only allowed at module level", statement.range())
                    );
                }
                for alias in &import.names {
                    scope.assigned.insert(alias_binding(alias));
                }
                Ok(())
            }
            ast::Stmt::Global(global) => self.declare_global(global, scope),
            ast::Stmt::Nonlocal(nonlocal) => self.declare_nonlocal(nonlocal, scope),
            ast::Stmt::Expr(expr_stmt) => self.visit_expr(&expr_stmt.value, context, scope),
            ast::Stmt::Pass(_) => Ok(()),
            ast::Stmt::Break(break_stmt) => {
                if context.in_except_star {
                    return Err(self.issue_at(
                        "'break', 'continue' and 'return' cannot appear in an except* block",
                        break_stmt.range,
                    ));
                }
                if !context.in_loop {
                    return Err(self.issue_at("'break' outside loop", break_stmt.range));
                }
                Ok(())
            }
            ast::Stmt::Continue(continue_stmt) => {
                if context.in_except_star {
                    return Err(self.issue_at(
                        "'break', 'continue' and 'return' cannot appear in an except* block",
                        continue_stmt.range,
                    ));
                }
                if !context.in_loop {
                    return Err(
                        self.issue_at("'continue' not properly in loop", continue_stmt.range)
                    );
                }
                Ok(())
            }
            ast::Stmt::TypeAlias(alias) => {
                self.visit_type_params(&alias.type_params)?;
                self.visit_expr(
                    &alias.value,
                    WalkContext::restricted(AwaitRestriction::TypeAlias),
                    scope,
                )
            }
        }
    }

    fn visit_function(
        &self,
        head: FunctionHead<'_>,
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        let FunctionHead {
            name,
            range,
            is_async,
            type_params,
            args,
            body,
            decorators,
            returns,
        } = head;
        if name.as_str() == "__debug__" {
            return Err(self.issue_at("cannot assign to __debug__", range));
        }
        self.visit_type_params(type_params)?;
        self.check_duplicate_arguments(args)?;
        self.check_bare_star(args, byte_offset(range.start()))?;
        for decorator in decorators {
            self.visit_expr(decorator, context, scope)?;
        }
        self.visit_args(args, context, scope)?;
        if let Some(returns) = returns {
            self.visit_expr(returns, context, scope)?;
        }
        scope.assigned.insert(name.to_string());
        let params = argument_names(args);
        let mut bindings = collect_bindings(body);
        bindings.extend(params.iter().cloned());
        let mut function_scope = Scope::new(ScopeKind::Function, params, bindings, Some(scope));
        function_scope.comprehension_iterations.clear();
        function_scope.class_comprehension = false;
        let is_async_generator = is_async && body_has_yield(body);
        self.visit_body(
            body,
            WalkContext::function(is_async, is_async_generator),
            &mut function_scope,
        )
    }

    /// Validates PEP 695 type parameters. Their scope is never async, so
    /// `await` there gets a construct-specific error message.
    fn visit_type_params(&self, params: &[ast::TypeParam]) -> Result<(), Issue> {
        // CPython validates every name first, then the PEP 696 ordering: a
        // duplicate after a default reports the duplicate, not the ordering.
        let mut seen: HashSet<&str> = HashSet::new();
        for param in params {
            let name = match param {
                ast::TypeParam::TypeVar(p) => p.name.as_str(),
                ast::TypeParam::TypeVarTuple(p) => p.name.as_str(),
                ast::TypeParam::ParamSpec(p) => p.name.as_str(),
            };
            if !seen.insert(name) {
                return Err(
                    self.issue_at(format!("duplicate type parameter '{name}'"), param.range())
                );
            }
        }
        let mut default_seen = false;
        for param in params {
            let name = match param {
                ast::TypeParam::TypeVar(p) => p.name.as_str(),
                ast::TypeParam::TypeVarTuple(p) => p.name.as_str(),
                ast::TypeParam::ParamSpec(p) => p.name.as_str(),
            };
            let default = self.type_param_defaults.for_param(param);
            if default.is_none() && default_seen {
                return Err(self.issue_at(
                    format!("non-default type parameter '{name}' follows default type parameter"),
                    param.range(),
                ));
            }
            if default.is_some() {
                default_seen = true;
            }
            let default_restriction = match param {
                ast::TypeParam::TypeVar(_) => AwaitRestriction::TypeVarDefault,
                ast::TypeParam::TypeVarTuple(_) => AwaitRestriction::TypeVarTupleDefault,
                ast::TypeParam::ParamSpec(_) => AwaitRestriction::ParamSpecDefault,
            };
            if let ast::TypeParam::TypeVar(type_var) = param {
                if let Some(bound) = &type_var.bound {
                    let mut scope =
                        Scope::new(ScopeKind::Function, HashSet::new(), HashSet::new(), None);
                    self.visit_expr(
                        bound,
                        WalkContext::restricted(AwaitRestriction::TypeVarBound),
                        &mut scope,
                    )?;
                }
            }
            if let Some(default) = default {
                let mut scope =
                    Scope::new(ScopeKind::Function, HashSet::new(), HashSet::new(), None);
                self.visit_expr(
                    default,
                    WalkContext::restricted(default_restriction),
                    &mut scope,
                )?;
            }
        }
        Ok(())
    }

    /// CPython rejects a repeated parameter name in a `def` or `lambda`.
    fn check_duplicate_arguments(&self, args: &ast::Arguments) -> Result<(), Issue> {
        let mut names = HashSet::new();
        for arg in args
            .posonlyargs
            .iter()
            .chain(args.args.iter())
            .chain(args.kwonlyargs.iter())
        {
            if !names.insert(arg.def.arg.to_string()) {
                return Err(self.issue_at(
                    format!(
                        "duplicate argument '{}' in function definition",
                        arg.def.arg
                    ),
                    arg.def.range,
                ));
            }
        }
        for arg in [args.vararg.as_deref(), args.kwarg.as_deref()]
            .into_iter()
            .flatten()
        {
            if !names.insert(arg.arg.to_string()) {
                return Err(self.issue_at(
                    format!("duplicate argument '{}' in function definition", arg.arg),
                    arg.range,
                ));
            }
        }
        Ok(())
    }

    /// A bare `*` must be followed by keyword-only parameters; `def f(*, **kw)`
    /// is rejected even though the parser accepts the shape.
    fn check_bare_star(&self, args: &ast::Arguments, search_start: usize) -> Result<(), Issue> {
        if args.vararg.is_some() || !args.kwonlyargs.is_empty() {
            return Ok(());
        }
        let Some(kwarg) = &args.kwarg else {
            return Ok(());
        };
        let end = byte_offset(kwarg.range.start());
        let Some(position) = bare_star_position(self.source, search_start, end) else {
            return Ok(());
        };
        let range = TextRange::empty(TextSize::from(position as u32));
        Err(self.issue_at("named arguments must follow bare *", range))
    }

    fn visit_args(
        &self,
        args: &ast::Arguments,
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        for arg in args
            .posonlyargs
            .iter()
            .chain(args.args.iter())
            .chain(args.kwonlyargs.iter())
        {
            if let Some(annotation) = &arg.def.annotation {
                self.visit_expr(annotation, context, scope)?;
            }
            if let Some(default) = &arg.default {
                self.visit_expr(default, context, scope)?;
            }
        }
        for arg in [args.vararg.as_deref(), args.kwarg.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(annotation) = &arg.annotation {
                self.visit_expr(annotation, context, scope)?;
            }
        }
        Ok(())
    }

    fn visit_for(
        &self,
        target: &ast::Expr,
        iter: &ast::Expr,
        body: &[ast::Stmt],
        orelse: &[ast::Stmt],
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        self.check_target(target, TargetUse::For, false)?;
        collect_target_names(target, &mut scope.assigned);
        self.visit_expr(iter, context, scope)?;
        let body_context = WalkContext {
            in_loop: true,
            ..context
        };
        self.visit_body(body, body_context, scope)?;
        self.visit_body(orelse, context, scope)
    }

    fn visit_with(
        &self,
        items: &[ast::WithItem],
        body: &[ast::Stmt],
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        for item in items {
            self.visit_expr(&item.context_expr, context, scope)?;
            if let Some(target) = &item.optional_vars {
                self.check_target(target, TargetUse::With, false)?;
                collect_target_names(target, &mut scope.assigned);
            }
        }
        self.visit_body(body, context, scope)
    }

    fn visit_try(
        &self,
        parts: TryParts<'_>,
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        let TryParts {
            body,
            handlers,
            orelse,
            finalbody,
            except_star,
        } = parts;
        self.visit_body(body, context, scope)?;
        for handler in handlers {
            let ast::ExceptHandler::ExceptHandler(handler) = handler;
            if let Some(type_) = &handler.type_ {
                self.visit_expr(type_, context, scope)?;
            }
            if let Some(name) = &handler.name {
                scope.assigned.insert(name.to_string());
            }
            let handler_context = if except_star {
                WalkContext {
                    in_except_star: true,
                    ..context
                }
            } else {
                context
            };
            self.visit_body(&handler.body, handler_context, scope)?;
        }
        self.visit_body(orelse, context, scope)?;
        self.visit_body(finalbody, context, scope)
    }

    fn declare_global(&self, global: &ast::StmtGlobal, scope: &mut Scope) -> Result<(), Issue> {
        for name in &global.names {
            let name = name.as_str();
            if scope.params.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is parameter and global"),
                    global.range,
                ));
            }
            if scope.nonlocals.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is nonlocal and global"),
                    global.range,
                ));
            }
            if scope.used.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is used prior to global declaration"),
                    global.range,
                ));
            }
            if scope.assigned.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is assigned to before global declaration"),
                    global.range,
                ));
            }
            scope.globals.insert(name.to_string());
        }
        Ok(())
    }

    fn declare_nonlocal(
        &self,
        nonlocal: &ast::StmtNonlocal,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        if scope.kind == ScopeKind::Module {
            return Err(self.issue_at(
                "nonlocal declaration not allowed at module level",
                nonlocal.range,
            ));
        }
        for name in &nonlocal.names {
            let name = name.as_str();
            if scope.params.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is parameter and nonlocal"),
                    nonlocal.range,
                ));
            }
            if scope.globals.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is nonlocal and global"),
                    nonlocal.range,
                ));
            }
            if scope.used.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is used prior to nonlocal declaration"),
                    nonlocal.range,
                ));
            }
            if scope.assigned.contains(name) {
                return Err(self.issue_at(
                    format!("name '{name}' is assigned to before nonlocal declaration"),
                    nonlocal.range,
                ));
            }
            let mangled = mangle_private(name, scope.mangle.as_deref());
            if !scope
                .enclosing
                .iter()
                .any(|bindings| bindings.contains(&*mangled))
            {
                return Err(self.issue_at(
                    format!("no binding for nonlocal '{mangled}' found"),
                    nonlocal.range,
                ));
            }
            scope.nonlocals.insert(name.to_string());
        }
        Ok(())
    }

    fn visit_expr(
        &self,
        expr: &ast::Expr,
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        match expr {
            ast::Expr::BoolOp(expr) => {
                for value in &expr.values {
                    self.visit_expr(value, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::NamedExpr(expr) => {
                self.check_target(&expr.target, TargetUse::Assign, true)?;
                collect_target_names(&expr.target, &mut scope.assigned);
                self.visit_expr(&expr.value, context, scope)
            }
            ast::Expr::BinOp(expr) => {
                self.visit_expr(&expr.left, context, scope)?;
                self.visit_expr(&expr.right, context, scope)
            }
            ast::Expr::UnaryOp(expr) => self.visit_expr(&expr.operand, context, scope),
            ast::Expr::Lambda(expr) => {
                self.check_duplicate_arguments(&expr.args)?;
                self.check_bare_star(&expr.args, byte_offset(expr.range.start()))?;
                self.visit_args(&expr.args, context, scope)?;
                let params = argument_names(&expr.args);
                let mut lambda_scope =
                    Scope::new(ScopeKind::Function, params.clone(), params, Some(scope));
                lambda_scope.comprehension_iterations.clear();
                lambda_scope.class_comprehension = false;
                self.visit_expr(
                    &expr.body,
                    WalkContext::function(false, false),
                    &mut lambda_scope,
                )
            }
            ast::Expr::IfExp(expr) => {
                self.visit_expr(&expr.test, context, scope)?;
                self.visit_expr(&expr.body, context, scope)?;
                self.visit_expr(&expr.orelse, context, scope)
            }
            ast::Expr::Dict(expr) => {
                for key in expr.keys.iter().flatten() {
                    self.visit_expr(key, context, scope)?;
                }
                for value in &expr.values {
                    self.visit_expr(value, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::Set(expr) => {
                for element in &expr.elts {
                    self.visit_expr(element, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::ListComp(expr) => self.visit_comprehension(
                &expr.generators,
                &[&expr.elt],
                ComprehensionKind::List,
                expr.range,
                context,
                scope,
            ),
            ast::Expr::SetComp(expr) => self.visit_comprehension(
                &expr.generators,
                &[&expr.elt],
                ComprehensionKind::Set,
                expr.range,
                context,
                scope,
            ),
            ast::Expr::DictComp(expr) => self.visit_comprehension(
                &expr.generators,
                &[&expr.key, &expr.value],
                ComprehensionKind::Dict,
                expr.range,
                context,
                scope,
            ),
            ast::Expr::GeneratorExp(expr) => self.visit_comprehension(
                &expr.generators,
                &[&expr.elt],
                ComprehensionKind::Generator,
                expr.range,
                context,
                scope,
            ),
            ast::Expr::Await(expr) => {
                if !context.async_context {
                    if let Some(restriction) = context.await_restriction {
                        return Err(self.issue_at(restriction.message(), expr.range));
                    }
                    let message = if context.in_function {
                        "'await' outside async function"
                    } else {
                        "'await' outside function"
                    };
                    return Err(self.issue_at(message, expr.range));
                }
                self.visit_expr(&expr.value, context, scope)
            }
            ast::Expr::Yield(expr) => {
                if let Some(kind) = context.comprehension {
                    return Err(self.issue_at(kind.yield_message(), expr.range));
                }
                if !context.in_function {
                    return Err(self.issue_at("'yield' outside function", expr.range));
                }
                if let Some(value) = &expr.value {
                    self.visit_expr(value, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::YieldFrom(expr) => {
                if let Some(kind) = context.comprehension {
                    return Err(self.issue_at(kind.yield_message(), expr.range));
                }
                if !context.in_function {
                    return Err(self.issue_at("'yield' outside function", expr.range));
                }
                if context.in_async_function {
                    return Err(self.issue_at("'yield from' inside async function", expr.range));
                }
                self.visit_expr(&expr.value, context, scope)
            }
            ast::Expr::Compare(expr) => {
                self.check_identity_comparison(expr)?;
                self.visit_expr(&expr.left, context, scope)?;
                for comparator in &expr.comparators {
                    self.visit_expr(comparator, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::Call(expr) => {
                self.check_generator_argument(expr)?;
                self.visit_expr(&expr.func, context, scope)?;
                for arg in &expr.args {
                    self.visit_expr(arg, context, scope)?;
                }
                for keyword in &expr.keywords {
                    self.visit_expr(&keyword.value, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::FormattedValue(expr) => {
                self.visit_expr(&expr.value, context, scope)?;
                if let Some(spec) = &expr.format_spec {
                    self.visit_expr(spec, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::JoinedStr(expr) => {
                for value in &expr.values {
                    self.visit_expr(value, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::Constant(_) => Ok(()),
            ast::Expr::Attribute(expr) => self.visit_expr(&expr.value, context, scope),
            ast::Expr::Subscript(expr) => {
                self.visit_expr(&expr.value, context, scope)?;
                self.visit_expr(&expr.slice, context, scope)
            }
            ast::Expr::Starred(expr) => self.visit_expr(&expr.value, context, scope),
            ast::Expr::Name(expr) => {
                if matches!(expr.ctx, ast::ExprContext::Load) {
                    scope.used.insert(expr.id.to_string());
                }
                Ok(())
            }
            ast::Expr::List(expr) => {
                for element in &expr.elts {
                    self.visit_expr(element, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::Tuple(expr) => {
                for element in &expr.elts {
                    self.visit_expr(element, context, scope)?;
                }
                Ok(())
            }
            ast::Expr::Slice(expr) => {
                for bound in [&expr.lower, &expr.upper, &expr.step].into_iter().flatten() {
                    self.visit_expr(bound, context, scope)?;
                }
                Ok(())
            }
        }
    }

    /// Checks the operands of `is`/`is not` and emits CPython's
    /// `SyntaxWarning` when a non-singleton constant is compared by identity.
    fn check_identity_comparison(&self, compare: &ast::ExprCompare) -> Result<(), Issue> {
        let mut left: &ast::Expr = &compare.left;
        let mut left_argument = identity_check_argument(left);
        for (operator, right) in compare.ops.iter().zip(compare.comparators.iter()) {
            let right_argument = identity_check_argument(right);
            if matches!(operator, ast::CmpOp::Is | ast::CmpOp::IsNot)
                && (!left_argument || !right_argument)
            {
                let literal = if !left_argument { left } else { right };
                let kind = identity_literal_type(literal);
                let (name, suggestion) = if *operator == ast::CmpOp::Is {
                    ("is", "==")
                } else {
                    ("is not", "!=")
                };
                let message =
                    format!("\"{name}\" with '{kind}' literal. Did you mean \"{suggestion}\"?");
                self.warn_at(&message, compare.range)?;
            }
            left = right;
            left_argument = right_argument;
        }
        Ok(())
    }

    /// Visits a comprehension. The outermost iterable is evaluated in the
    /// enclosing scope (its uses count there); everything else lives in the
    /// comprehension's own scope, so its names do not leak into declaration
    /// checks.
    fn visit_comprehension(
        &self,
        generators: &[ast::Comprehension],
        bodies: &[&ast::Expr],
        kind: ComprehensionKind,
        range: TextRange,
        context: WalkContext,
        scope: &mut Scope,
    ) -> Result<(), Issue> {
        // A list/set/dict comprehension whose own clauses await or iterate
        // asynchronously is an asynchronous comprehension, which is only legal
        // in an async scope. Generator expressions are async generators and may
        // appear anywhere.
        if kind != ComprehensionKind::Generator
            && !context.async_context
            && comprehension_is_async(generators, bodies)
        {
            return Err(self.issue_at(
                "asynchronous comprehension outside of an asynchronous function",
                range,
            ));
        }
        let class_context = scope.kind == ScopeKind::Class || scope.class_comprehension;
        let mut iterations: Vec<HashSet<String>> = Vec::with_capacity(generators.len());
        for generator in generators {
            let mut names = HashSet::new();
            collect_target_names(&generator.target, &mut names);
            iterations.push(names);
        }
        // Assignment expressions anywhere in an iterable expression (including
        // nested comprehensions and lambdas inside it) are illegal.
        for generator in generators {
            let mut found = Vec::new();
            collect_named_expressions(&generator.iter, false, &mut found);
            if let Some((_, range)) = found.first() {
                return Err(self.issue_at(
                    "assignment expression cannot be used in a comprehension iterable expression",
                    *range,
                ));
            }
        }
        // Inside the comprehension body, an assignment expression may not
        // rebind an iteration variable (of this or an enclosing comprehension).
        for (index, generator) in generators.iter().enumerate() {
            for condition in &generator.ifs {
                self.check_comprehension_named_expressions(
                    condition,
                    Some(index),
                    &iterations,
                    scope,
                    class_context,
                )?;
            }
        }
        for body in bodies {
            self.check_comprehension_named_expressions(
                body,
                None,
                &iterations,
                scope,
                class_context,
            )?;
        }

        let mut comprehension_scope = Scope::new(
            ScopeKind::Function,
            HashSet::new(),
            HashSet::new(),
            Some(scope),
        );
        comprehension_scope
            .comprehension_iterations
            .extend(iterations);
        comprehension_scope.class_comprehension = class_context;
        let comprehension_context = context.comprehension_scope(kind);
        for (index, generator) in generators.iter().enumerate() {
            self.check_target(&generator.target, TargetUse::For, false)?;
            if index == 0 {
                self.visit_expr(&generator.iter, context, scope)?;
            } else {
                self.visit_expr(
                    &generator.iter,
                    comprehension_context,
                    &mut comprehension_scope,
                )?;
            }
            for condition in &generator.ifs {
                self.visit_expr(condition, comprehension_context, &mut comprehension_scope)?;
            }
        }
        for body in bodies {
            self.visit_expr(body, comprehension_context, &mut comprehension_scope)?;
        }
        Ok(())
    }

    /// Applies CPython's assignment-expression rules to the named expressions
    /// in one comprehension body or condition.
    fn check_comprehension_named_expressions(
        &self,
        expr: &ast::Expr,
        condition_of: Option<usize>,
        iterations: &[HashSet<String>],
        scope: &Scope,
        class_context: bool,
    ) -> Result<(), Issue> {
        let mut found = Vec::new();
        collect_named_expressions(expr, true, &mut found);
        for (name, range) in found {
            if class_context {
                return Err(self.issue_at(
                    "assignment expression within a comprehension cannot be used in a class body",
                    range,
                ));
            }
            let declaration = iterations.iter().position(|names| names.contains(&name));
            if let (Some(index), Some(declaration)) = (condition_of, declaration) {
                if declaration > index {
                    return Err(self.issue_at(
                        format!(
                            "comprehension inner loop cannot rebind assignment expression target '{name}'"
                        ),
                        range,
                    ));
                }
            }
            if declaration.is_some()
                || scope
                    .comprehension_iterations
                    .iter()
                    .any(|names| names.contains(&name))
            {
                return Err(self.issue_at(
                    format!(
                        "assignment expression cannot rebind comprehension iteration variable '{name}'"
                    ),
                    range,
                ));
            }
        }
        Ok(())
    }

    /// CPython requires a generator expression used as a call argument to be
    /// parenthesized unless it is the sole argument.
    fn check_generator_argument(&self, call: &ast::ExprCall) -> Result<(), Issue> {
        if call.args.len() == 1 && call.keywords.is_empty() {
            return Ok(());
        }
        for argument in &call.args {
            if let ast::Expr::GeneratorExp(generator) = argument {
                // A parenthesized genexp node spans its parentheses (the
                // parser's `"(" elt CompFor ")"` rule), so the first byte of
                // its range is the `(` itself. The old preceding-character
                // check only recognised a genexp as the first token after an
                // opening paren, rejecting valid forms such as
                // `map(id, (x for x in y))`.
                let start = byte_offset(generator.range.start());
                let parenthesized = self
                    .source
                    .get(start..)
                    .is_some_and(|rest| rest.starts_with('('));
                if !parenthesized {
                    return Err(self.issue_at(
                        "Generator expression must be parenthesized",
                        generator.range,
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Emits one compiler `SyntaxWarning` with `filename` and `line`.
///
/// Returns `Some(message)` when the active filters escalate the warning to an
/// error; the caller then raises a `SyntaxError` carrying that message, which
/// is what CPython's compiler does.
fn emit_syntax_warning(filename: &str, message: &str, line: usize) -> Option<String> {
    let message_value = value::str_alloc(message.to_string());
    let category = exc::exception_class(exc::SYNTAX_WARNING);
    let filename_value = value::str_alloc(filename.to_string());
    let line_value = int_value(line as i64);
    let roots = heap::root_values(&[message_value, category, filename_value, line_value]);
    let args = [
        message_value,
        category,
        filename_value,
        line_value,
        value::NONE,
        value::NONE,
        value::NONE,
    ];
    // Prefer the Python-level `warnings.warn_explicit`: filters installed by
    // `warnings.simplefilter`/`catch_warnings` live in that module (and a
    // filter with action `error` raises the category there). Calling the
    // native dispatcher directly would bypass the Python wrapper and silently
    // emit a warning when the user asked for an exception. Fall back to the
    // native entry point before `warnings` has been imported.
    let warnings = modules::module_value_by_name("warnings");
    let function = if warnings != value::NONE {
        methods::getattr(warnings, b"warn_explicit".as_ptr(), "warn_explicit".len())
    } else {
        value::NONE
    };
    if exc::pending() {
        exc::clear();
    }
    let function_roots = heap::root_values(std::slice::from_ref(&function));
    if value::as_function(function).is_some() {
        let _ = runtime_builtins::call(function, args.len(), args.as_ptr());
    } else {
        crate::modules::warnings::call("warn_explicit", &args);
    }
    heap::release_roots(function_roots);
    heap::release_roots(roots);
    if !exc::pending() {
        return None;
    }
    let tag = exc::pending_tag();
    let escalated =
        u32::try_from(tag).is_ok_and(|tag| exc::tag_is_subclass(tag, exc::SYNTAX_WARNING));
    exc::clear();
    escalated.then(|| syntax_message_from_warning(message))
}

/// CPython's compiler drops the "Such sequences will not work in the future"
/// clause when an invalid-escape warning becomes an error.
fn syntax_message_from_warning(message: &str) -> String {
    message.replace(". Such sequences will not work in the future.", "")
}

/// Emits the `SyntaxWarning`s CPython's compiler produces for invalid escape
/// sequences. Returns the `SyntaxError` to raise when a warning filter
/// escalates one of them.
fn emit_lexical_warnings(source: &str, filename: &str) -> Option<Issue> {
    let chars: Vec<char> = source.chars().collect();
    let mut byte_offsets = Vec::with_capacity(chars.len() + 1);
    let mut offset = 0usize;
    for ch in &chars {
        byte_offsets.push(offset);
        offset += ch.len_utf8();
    }
    byte_offsets.push(offset);
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch != '\'' && ch != '"' {
            index += 1;
            continue;
        }
        // A string's prefix is the run of ASCII letters directly before it, as
        // long as that run is not part of a larger identifier.
        let mut prefix_start = index;
        while prefix_start > 0 && chars[prefix_start - 1].is_ascii_alphabetic() {
            prefix_start -= 1;
        }
        let prefix: String = chars[prefix_start..index].iter().collect();
        let real_prefix = prefix_start == 0
            || !(chars[prefix_start - 1].is_alphanumeric() || chars[prefix_start - 1] == '_');
        let prefix = if real_prefix {
            prefix.to_ascii_lowercase()
        } else {
            String::new()
        };
        let meaningful_prefix = prefix
            .chars()
            .all(|prefix| matches!(prefix, 'r' | 'b' | 'u' | 'f' | 't'));
        let raw = prefix.contains('r');
        let quote_length =
            if chars[index..].len() >= 3 && chars[index + 1] == ch && chars[index + 2] == ch {
                3
            } else {
                1
            };
        let content_start = index + quote_length;
        let mut cursor = content_start;
        let mut content_end = chars.len();
        if quote_length == 3 {
            while cursor < chars.len() {
                if chars[cursor] == '\\' {
                    cursor += 2;
                } else if cursor + 2 < chars.len()
                    && chars[cursor] == ch
                    && chars[cursor + 1] == ch
                    && chars[cursor + 2] == ch
                {
                    content_end = cursor;
                    cursor += 3;
                    break;
                } else {
                    cursor += 1;
                }
            }
            if content_end == chars.len() {
                cursor = chars.len();
            }
        } else {
            while cursor < chars.len() {
                if chars[cursor] == '\\' {
                    cursor += 2;
                } else if chars[cursor] == ch || chars[cursor] == '\n' {
                    content_end = cursor;
                    cursor += 1;
                    break;
                } else {
                    cursor += 1;
                }
            }
        }
        if meaningful_prefix && !raw {
            if let Some((escape_index, escape_char)) =
                first_invalid_escape(&chars, content_start, content_end)
            {
                let message = invalid_escape_message(escape_char);
                let line = 1 + chars[..escape_index].iter().filter(|&&c| c == '\n').count();
                if let Some(escalated) = emit_syntax_warning(filename, &message, line) {
                    let start = byte_offsets[escape_index];
                    let end = byte_offsets[(escape_index + 2).min(chars.len())];
                    let (line_number, column) = line_column_of(source, start);
                    let mut issue = Issue::syntax(escalated);
                    issue.line = line_number;
                    issue.offset = Some(column);
                    let (end_line, end_column) = line_column_of(source, end);
                    issue.end_line = Some(end_line);
                    issue.end_offset = Some(end_column);
                    issue.text = source_line_text(source, line_number);
                    return Some(issue);
                }
            }
        }
        index = cursor.max(index + 1);
    }
    None
}

/// Byte/character position of the first invalid escape in a non-raw string.
fn first_invalid_escape(chars: &[char], start: usize, end: usize) -> Option<(usize, char)> {
    let mut index = start;
    while index < end {
        if chars[index] != '\\' {
            index += 1;
            continue;
        }
        let &next = chars.get(index + 1)?;
        match next {
            '\\' | '\'' | '"' | 'a' | 'b' | 'f' | 'n' | 'r' | 't' | 'v' | '\n' => {
                index += 2;
            }
            '0'..='7' => {
                index += 2;
                let mut digits = 1;
                while digits < 3
                    && index < end
                    && matches!(chars.get(index), Some(next) if ('0'..='7').contains(next))
                {
                    index += 1;
                    digits += 1;
                }
            }
            'x' => {
                if index + 3 < end
                    && chars[index + 2].is_ascii_hexdigit()
                    && chars[index + 3].is_ascii_hexdigit()
                {
                    index += 4;
                } else {
                    return None;
                }
            }
            'N' => {
                if chars.get(index + 2) == Some(&'{') {
                    index += 3;
                } else {
                    return None;
                }
            }
            'u' => {
                if index + 5 < end
                    && chars[index + 2..index + 6]
                        .iter()
                        .all(char::is_ascii_hexdigit)
                {
                    index += 6;
                } else {
                    return None;
                }
            }
            'U' => {
                if index + 9 < end
                    && chars[index + 2..index + 10]
                        .iter()
                        .all(char::is_ascii_hexdigit)
                {
                    index += 10;
                } else {
                    return None;
                }
            }
            other => return Some((index, other)),
        }
    }
    None
}

fn invalid_escape_message(escape: char) -> String {
    format!(
        "\"\\{escape}\" is an invalid escape sequence. Such sequences will not work in the future. Did you mean \"\\\\{escape}\"? A raw string is also an option."
    )
}

/// Emits the `SyntaxWarning`s produced by the compiler's lexical checks and
/// returns the `SyntaxError` a warning filter may have escalated.
fn compiler_lexical_issue(source: &str, filename: &str) -> Option<Issue> {
    // The tokenizer accepts deprecated numeric literals (`1and x`) but reports
    // them like CPython's compiler: a `SyntaxWarning`, or a `SyntaxError` when
    // an error filter escalates it.
    for warning in rustpython_parser::lexical_warnings(source) {
        let line = line_of_offset(source, warning.location);
        if let Some(message) = emit_syntax_warning(filename, &warning.message, line) {
            return Some(Issue::syntax(message));
        }
    }
    emit_lexical_warnings(source, filename)
}

/// Raises an `Issue` with the source-position keywords CPython's
/// `SyntaxError` exposes.
fn raise_issue(issue: &Issue, filename: &str) -> i64 {
    let roots = heap::root_values(&[]);
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(6);
    let mut push_value = |name: &str, item: i64| {
        heap::root_values(std::slice::from_ref(&item));
        keywords.push((name.to_string(), item));
    };
    let filename_value = value::str_alloc(filename.to_string());
    push_value("filename", filename_value);
    let line_value = int_value(issue.line as i64);
    push_value("lineno", line_value);
    if let Some(offset) = issue.offset {
        let offset_value = int_value(offset as i64);
        push_value("offset", offset_value);
    }
    if let Some(end_line) = issue.end_line {
        let end_line_value = int_value(end_line as i64);
        push_value("end_lineno", end_line_value);
    }
    if let Some(end_offset) = issue.end_offset {
        let end_offset_value = int_value(end_offset as i64);
        push_value("end_offset", end_offset_value);
    }
    if let Some(text) = &issue.text {
        let text_value = value::str_alloc(text.clone());
        push_value("text", text_value);
    }
    let message = issue.message.clone();
    let exception =
        exc::exception_value_with_keywords(issue.tag, &message, vec![message.clone()], keywords);
    heap::release_roots(roots);
    exc::raise_value(exception)
}

/// `__future__.CO_FUTURE_BARRY_AS_BDFL`.
const CO_FUTURE_BARRY_AS_BDFL: i64 = 0x0040_0000;

/// CPython's `PyCF_DONT_IMPLY_DEDENT`.
const PYCF_DONT_IMPLY_DEDENT: i64 = 0x0000_0200;
/// CPython's `PyCF_ONLY_AST`.
const PYCF_ONLY_AST: i64 = 0x0000_0400;
/// CPython's `PyCF_ALLOW_TOP_LEVEL_AWAIT`.
const PYCF_ALLOW_TOP_LEVEL_AWAIT: i64 = 0x0000_2000;
/// CPython's `PyCF_ALLOW_INCOMPLETE_INPUT`.
const PYCF_ALLOW_INCOMPLETE_INPUT: i64 = 0x0000_4000;

/// Parses `text` and applies the CPython-compatible source checks.
fn parse_checked(
    text: &str,
    mode: UnitMode,
    filename: &str,
    barry_flag: bool,
) -> Result<ast::Mod, Issue> {
    parse_checked_full(text, mode, filename, barry_flag, false).map(|(module, _)| module)
}

/// [`parse_checked`] plus the PEP 750 template literals referenced by the
/// parsed AST.
fn parse_checked_full(
    text: &str,
    mode: UnitMode,
    filename: &str,
    barry_flag: bool,
    allow_top_level_await: bool,
) -> Result<(ast::Mod, Arc<Vec<TemplateString>>), Issue> {
    // A long run of prefix unary operators nests the AST (and the parser's
    // recursion) once per operator. CPython's parser stack limit reports
    // MemoryError("Parser stack overflowed - Python source too complex to
    // parse") long before its C stack would overflow; the recursive descent
    // here must do the same instead of aborting on a Rust stack overflow.
    if let Some(issue) = parser_stack_overflow_issue(text) {
        return Err(issue);
    }
    let barry = barry_flag || source_enables_barry(text);
    if barry {
        // With Barry as BDFL the spellings swap: `!=` is rejected and `<>` is
        // parsed as `!=`. The rewrite keeps byte offsets stable.
        let (_, not_equals) = code_operator_positions(text);
        if let Some(position) = not_equals.first().copied() {
            return Err(operator_issue(
                text,
                position,
                "with Barry as BDFL, use '<>' instead of '!='",
            ));
        }
        if let Some(rewritten) = rewrite_diamond_operators(text) {
            let (module, defaults) = parse_with_repair(&rewritten, mode, filename)
                .map_err(|error| parse_issue(text, &error))?;
            return finish_parsed(
                rewritten.as_str(),
                module,
                &defaults,
                text,
                filename,
                allow_top_level_await,
            );
        }
    }
    let (module, defaults) =
        parse_with_repair(text, mode, filename).map_err(|error| parse_issue(text, &error))?;
    finish_parsed(
        text,
        module,
        &defaults,
        text,
        filename,
        allow_top_level_await,
    )
}

/// Resolves template-string placeholders, validates the AST and returns the
/// unit payload. `error_text` is the source the positions refer to (the Barry
/// rewrite preserves offsets, so it is the original text for diagnostics).
fn finish_parsed(
    source: &str,
    module: ast::Mod,
    type_param_defaults: &TypeParamDefaults,
    error_text: &str,
    filename: &str,
    allow_top_level_await: bool,
) -> Result<(ast::Mod, Arc<Vec<TemplateString>>), Issue> {
    let parsed = rustpython_parser::template::resolve_module(source, module).map_err(|error| {
        let mut issue = Issue::syntax(error.error.to_string());
        let (line, column) = line_column_of(error_text, byte_offset(error.location));
        issue.line = line;
        issue.offset = Some(column);
        issue.end_line = Some(line);
        issue.end_offset = Some(column);
        issue.text = source_line_text(error_text, line);
        issue
    })?;
    Validator {
        source: error_text,
        filename,
        allow_top_level_await,
        type_param_defaults,
    }
    .validate(&parsed.module)?;
    Ok((parsed.module, Arc::new(parsed.templates)))
}

/// Parses `text`, retrying once with blank-line continuations repaired.
///
/// CPython accepts an empty physical line directly after a line-continuation
/// backslash; this lexer emits a spurious logical newline for it. Replacing
/// that backslash with a space is equivalent (the continued line contains
/// only whitespace) and keeps every byte offset stable.
fn parse_with_repair(
    text: &str,
    mode: UnitMode,
    filename: &str,
) -> Result<(ast::Mod, TypeParamDefaults), ParseError> {
    match parse_tokens_and_type_params(text, mode, filename) {
        Ok(parsed) => Ok(parsed),
        Err(error) => match repair_blank_continuations(text) {
            Some(repaired) => parse_tokens_and_type_params(&repaired, mode, filename),
            None => Err(error),
        },
    }
}

/// Lexes and parses one source text, retaining the PEP 696 type-parameter
/// defaults the parser strips before building the AST.
fn parse_tokens_and_type_params(
    text: &str,
    mode: UnitMode,
    filename: &str,
) -> Result<(ast::Mod, TypeParamDefaults), ParseError> {
    let mode = parse_mode(mode);
    let tokens: Vec<_> = lex_starts_at(text, mode, TextSize::default()).collect();
    let (tokens, defaults) =
        rustpython_parser::type_params::rewrite_tokens(text, filename, TextSize::default(), tokens);
    let module = parse_tokens(tokens, mode, filename)?;
    Ok((module, defaults))
}

/// Rewrites a code-level trailing `\` whose following physical line is blank.
fn repair_blank_continuations(text: &str) -> Option<String> {
    let positions = code_backslash_positions(text);
    let mut repaired: Option<String> = None;
    for position in positions {
        let rest = &text[position + 1..];
        let Some(newline) = rest.find('\n') else {
            continue;
        };
        if !rest[..newline].trim().is_empty() {
            continue;
        }
        let next_start = position + 1 + newline + 1;
        // A trailing backslash-newline at end of input is a hard error (the
        // continued line does not exist), not a blank physical line.
        if next_start >= text.len() {
            continue;
        }
        let next_end = text[next_start..]
            .find('\n')
            .map_or(text.len(), |index| next_start + index);
        if !text[next_start..next_end].trim().is_empty() {
            continue;
        }
        let output = repaired.get_or_insert_with(|| text.to_string());
        output.replace_range(position..position + 1, " ");
    }
    repaired
}

/// Code-level backslashes (those outside strings and comments).
fn code_backslash_positions(text: &str) -> Vec<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut positions = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        if ch == '#' {
            while index < chars.len() && chars[index].1 != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            let triple =
                index + 2 < chars.len() && chars[index + 1].1 == ch && chars[index + 2].1 == ch;
            if triple {
                index += 3;
                while index < chars.len() {
                    if chars[index].1 == '\\' {
                        index += 2;
                    } else if chars[index].1 == ch
                        && index + 2 < chars.len()
                        && chars[index + 1].1 == ch
                        && chars[index + 2].1 == ch
                    {
                        index += 3;
                        break;
                    } else {
                        index += 1;
                    }
                }
            } else {
                index += 1;
                while index < chars.len() {
                    if chars[index].1 == '\\' {
                        index += 2;
                    } else if chars[index].1 == ch {
                        index += 1;
                        break;
                    } else if chars[index].1 == '\n' {
                        break;
                    } else {
                        index += 1;
                    }
                }
            }
            continue;
        }
        if ch == '\\' {
            positions.push(offset);
            index += 1;
        }
        index += 1;
    }
    positions
}

/// Whether `text` starts with an active `from __future__ import
/// barry_as_FLUFL` (a relative `from .__future__` does not count).
fn source_enables_barry(text: &str) -> bool {
    if !text.contains("barry_as_FLUFL") {
        return false;
    }
    let mut stage = 0u8;
    for token in rustpython_parser::lexer::lex(text, Mode::Module) {
        let Ok((token, _)) = token else {
            continue;
        };
        match stage {
            0 => {
                if matches!(&token, rustpython_parser::Tok::From) {
                    stage = 1;
                }
            }
            1 => match &token {
                rustpython_parser::Tok::Name { name } if name.as_str() == "__future__" => {
                    stage = 2;
                }
                rustpython_parser::Tok::From => stage = 1,
                _ => stage = 0,
            },
            2 => {
                if matches!(&token, rustpython_parser::Tok::Import) {
                    stage = 3;
                } else {
                    stage = 0;
                }
            }
            _ => match &token {
                rustpython_parser::Tok::Name { name } if name.as_str() == "barry_as_FLUFL" => {
                    return true;
                }
                rustpython_parser::Tok::From => stage = 1,
                rustpython_parser::Tok::Newline | rustpython_parser::Tok::Semi => stage = 0,
                _ => {}
            },
        }
    }
    false
}

/// Code-level `<>` and `!=` occurrences (strings and comments skipped).
fn code_operator_positions(text: &str) -> (Vec<usize>, Vec<usize>) {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut diamonds = Vec::new();
    let mut not_equals = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        if ch == '#' {
            while index < chars.len() && chars[index].1 != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            let triple =
                index + 2 < chars.len() && chars[index + 1].1 == ch && chars[index + 2].1 == ch;
            if triple {
                index += 3;
                while index < chars.len() {
                    if chars[index].1 == '\\' {
                        index += 2;
                    } else if chars[index].1 == ch
                        && index + 2 < chars.len()
                        && chars[index + 1].1 == ch
                        && chars[index + 2].1 == ch
                    {
                        index += 3;
                        break;
                    } else {
                        index += 1;
                    }
                }
            } else {
                index += 1;
                while index < chars.len() {
                    if chars[index].1 == '\\' {
                        index += 2;
                    } else if chars[index].1 == ch {
                        index += 1;
                        break;
                    } else if chars[index].1 == '\n' {
                        break;
                    } else {
                        index += 1;
                    }
                }
            }
            continue;
        }
        if ch == '<'
            && index + 1 < chars.len()
            && chars[index + 1].1 == '>'
            && chars[index + 1].0 == offset + 1
        {
            diamonds.push(offset);
            index += 2;
            continue;
        }
        if ch == '!'
            && index + 1 < chars.len()
            && chars[index + 1].1 == '='
            && chars[index + 1].0 == offset + 1
        {
            not_equals.push(offset);
            index += 2;
            continue;
        }
        if ch == '\\' {
            index += 1;
        }
        index += 1;
    }
    (diamonds, not_equals)
}

fn rewrite_diamond_operators(text: &str) -> Option<String> {
    let (diamonds, _) = code_operator_positions(text);
    if diamonds.is_empty() {
        return None;
    }
    let mut rewritten = text.to_string();
    for position in diamonds {
        rewritten.replace_range(position..position + 2, "!=");
    }
    Some(rewritten)
}

fn operator_issue(text: &str, position: usize, message: &str) -> Issue {
    let (line, column) = line_column_of(text, position);
    let mut issue = Issue::syntax(message);
    issue.line = line;
    issue.offset = Some(column);
    issue.end_line = Some(line);
    issue.end_offset = Some(column + 2);
    issue.text = source_line_text(text, line);
    issue
}

/// CPython's `expected ':'` for a compound-statement header that reaches its
/// newline without the colon.
///
/// LALRPOP only names the expected terminal when the parser state allows
/// exactly one, so the message is recovered from the header line itself.
/// Headers that CPython reports as generic invalid syntax (a bare `if`, a
/// `case` outside a `match`) are left alone.
fn missing_colon_issue(text: &str, offset: usize) -> Option<Issue> {
    let (line, _) = line_column_of(text, offset);
    let header = text.lines().nth(line.checked_sub(1)?)?;
    if !is_compound_header(header) || has_top_level_colon(header) {
        return None;
    }
    let column = header.chars().count();
    let mut issue = Issue::syntax("expected ':'");
    issue.line = line;
    issue.offset = Some(column + 1);
    issue.end_line = Some(line);
    issue.end_offset = Some(column + 2);
    issue.text = source_line_text(text, line);
    Some(issue)
}

/// Whether `line` begins a compound-statement header whose missing colon
/// CPython reports as `expected ':'`.
fn is_compound_header(line: &str) -> bool {
    let line = line.trim_start();
    let word_len = line
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .unwrap_or(line.len());
    let word = &line[..word_len];
    let rest = line[word_len..].trim_start();
    match word {
        // `try` takes no operand, yet CPython expects the colon.
        "try" => true,
        // Contextual clauses: the parser knows they belong to an enclosing
        // statement, so the colon is the only expected token.
        "else" | "finally" => true,
        "if" | "elif" | "while" | "for" | "with" | "def" | "class" | "match" | "except" => {
            !rest.is_empty()
        }
        "async" => matches!(rest.split_whitespace().next(), Some("def" | "for" | "with")),
        _ => false,
    }
}

/// Whether `line` contains a `:` outside brackets and string literals.
fn has_top_level_colon(line: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if let Some(quote_char) = quote {
            if ch == '\\' {
                chars.next();
            } else if ch == quote_char {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ':' if depth == 0 => return true,
            '#' => return false,
            _ => {}
        }
    }
    false
}

/// Translates a parser error into CPython's message and position.
fn parse_issue(text: &str, error: &ParseError) -> Issue {
    let (line, column) = line_column_of(text, byte_offset(error.offset));
    // The grammar rejects a mixture of `except` and `except*` on one `try`
    // before the AST exists, so describe that rejection explicitly.
    if let Some(mixed) = mixed_except_issue(text) {
        if mixed.line == line {
            return mixed;
        }
    }
    if let Some(target) = bad_except_target(text, line) {
        return target;
    }
    if let Some(target) = named_expression_target_issue(text, byte_offset(error.offset)) {
        return target;
    }
    if let Some(target) = comprehension_target_issue(text, byte_offset(error.offset)) {
        return target;
    }
    let mut issue = match &error.error {
        ParseErrorType::Lexical(lexical) => lexical_issue(text, lexical),
        ParseErrorType::UnrecognizedToken(token, expected) => {
            if let Some(diamond) = diamond_issue(text, error.offset) {
                return diamond;
            }
            if expected.as_deref() == Some(":") {
                Issue::syntax("expected ':'")
            } else if *token == Tok::Newline {
                // LALRPOP only names the expected terminal when the parser
                // state has exactly one, so a compound-statement header that
                // runs into its newline (`try` on its own line) can lose
                // CPython's `expected ':'` diagnostic. Recover it from the
                // header line.
                match missing_colon_issue(text, byte_offset(error.offset)) {
                    Some(issue) => return issue,
                    None => Issue::syntax(error.error.to_string()),
                }
            } else if token_is_control(token) {
                Issue::syntax(format!("invalid non-printable character {token}"))
            } else {
                Issue::syntax(error.error.to_string())
            }
        }
        ParseErrorType::Eof => eof_issue(text),
        _ => Issue::syntax(error.error.to_string()),
    };
    if issue.offset.is_none() {
        issue.line = line;
        issue.offset = Some(column);
    }
    if issue.text.is_none() {
        issue.text = source_line_text(text, issue.line);
    }
    if error.error.is_tab_error() {
        issue.tag = ExcKind::TabError.tag();
    } else if error.error.is_indentation_error() {
        issue.tag = ExcKind::IndentationError.tag();
    }
    if parse_error_is_incomplete(text, error) {
        issue.incomplete = true;
    }
    issue
}

/// Whether CPython's tokenizer would have stopped at the end of the source
/// (`_is_end_of_source`), which `PyCF_ALLOW_INCOMPLETE_INPUT` reports as
/// `_IncompleteInputError` instead of a syntax error.
fn parse_error_is_incomplete(text: &str, error: &ParseError) -> bool {
    match &error.error {
        ParseErrorType::Eof => true,
        ParseErrorType::Lexical(LexicalErrorType::Eof) => true,
        ParseErrorType::Lexical(LexicalErrorType::StringError) => {
            let scan = scan_delimiters(text);
            let Some(start) = scan.unclosed_start else {
                return false;
            };
            if scan.unclosed_triple_quote {
                return true;
            }
            // A single-quoted literal that reaches a physical newline ends the
            // token there (CPython's E_EOLS) unless the newline itself is
            // escaped, in which case the literal runs to the end of input.
            let chars: Vec<char> = text.chars().collect();
            let mut index = start + 1;
            while index < chars.len() {
                if chars[index] == '\\' {
                    index += 2;
                    continue;
                }
                if chars[index] == '\n' {
                    return false;
                }
                index += 1;
            }
            // CPython only reports a single-quoted literal that runs off the
            // end of input as incomplete when it contains an escape (a plain
            // unterminated literal is an immediate tokenizer error).
            chars[start..].contains(&'\\')
        }
        ParseErrorType::Lexical(LexicalErrorType::FStringError(_))
        | ParseErrorType::Lexical(LexicalErrorType::TemplateError(_)) => {
            let scan = scan_delimiters(text);
            scan.unclosed_start.is_some()
        }
        // Interactive input that stops right after a compound-statement
        // header (`if 1:`, `else:`) fails with an indentation error at the
        // end of the source. CPython's tokenizer reports the missing suite as
        // incomplete input instead of a hard indentation error.
        _ => {
            error.error.is_indentation_error()
                && text
                    .get(byte_offset(error.offset)..)
                    .is_none_or(|rest| rest.trim().is_empty())
                && text
                    .get(..byte_offset(error.offset))
                    .unwrap_or(text)
                    .trim_end()
                    .ends_with(':')
        }
    }
}

/// Detects a prefix-unary chain long enough to overflow the parser's Rust
/// stack, reporting CPython's parser-stack MemoryError before parsing starts.
///
/// Only runs of `-`/`+`/`~` outside strings and comments count; whitespace and
/// explicit line continuations keep a run alive. The threshold is below the
/// measured crash depth (a 20 000-operator chain) while still accepting every
/// chain the official tests compile successfully.
fn parser_stack_overflow_issue(text: &str) -> Option<Issue> {
    const LIMIT: usize = 8_000;
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut run = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'#' => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            quote @ (b'\'' | b'"') => {
                let triple = index + 2 < bytes.len()
                    && bytes[index + 1] == quote
                    && bytes[index + 2] == quote;
                index += if triple { 3 } else { 1 };
                while index < bytes.len() {
                    if bytes[index] == b'\\' {
                        index += 2;
                        continue;
                    }
                    if triple {
                        if index + 2 < bytes.len()
                            && bytes[index] == quote
                            && bytes[index + 1] == quote
                            && bytes[index + 2] == quote
                        {
                            index += 3;
                            break;
                        }
                    } else if bytes[index] == quote {
                        index += 1;
                        break;
                    }
                    index += 1;
                }
            }
            b'-' | b'+' | b'~' => {
                run += 1;
                if run > LIMIT {
                    let mut issue = Issue::syntax(
                        "Parser stack overflowed - Python source too complex to parse",
                    );
                    issue.tag = ExcKind::MemoryError.tag();
                    return Some(issue);
                }
                index += 1;
            }
            b' ' | b'\t' | b'\r' | b'\n' | b'\\' => index += 1,
            _ => {
                run = 0;
                index += 1;
            }
        }
    }
    None
}

/// Translates a parser rejection at `:=` into CPython's
/// "cannot use assignment expressions with <kind>" message.
fn named_expression_target_issue(text: &str, offset: usize) -> Option<Issue> {
    if !text.get(offset..)?.starts_with(":=") {
        return None;
    }
    // CPython first parses the whole expression to the left of `:=`, then
    // reports its kind. A parenthesized operand is missing its closing paren
    // at this point, so try both the raw prefix and a repaired one.
    let prefix = &text[..offset];
    let repaired = if prefix.trim_start().starts_with('(') {
        Some(format!("{prefix})"))
    } else {
        None
    };
    for candidate in [prefix.to_string()].into_iter().chain(repaired) {
        let Ok(ast::Mod::Expression(expression)) = parse(&candidate, Mode::Expression, "<test>")
        else {
            continue;
        };
        let (kind, _) = target_kind(&expression.body);
        if kind == "name" || kind == "named expression" {
            // `x := 0` at statement level is reported as plain invalid syntax.
            return None;
        }
        let start = byte_offset(expression.body.range().start());
        let mut issue = Issue::syntax(format!("cannot use assignment expressions with {kind}"));
        let (line, column) = line_column_of(text, start);
        issue.line = line;
        issue.offset = Some(column);
        let (end_line, end_column) = line_column_of(text, offset);
        issue.end_line = Some(end_line);
        issue.end_offset = Some(end_column);
        issue.text = source_line_text(text, line);
        return Some(issue);
    }
    None
}

/// Detects `[a := 0, b := 1 for ...]`: CPython's parser parses the comma list
/// before `for` as if it were a comprehension target and asks for parentheses.
fn comprehension_target_issue(text: &str, offset: usize) -> Option<Issue> {
    let rest = text.get(offset..)?;
    if !rest.starts_with("for") {
        return None;
    }
    let after = rest[3..].chars().next();
    if after.is_some_and(|next| next == '_' || next.is_alphanumeric()) {
        return None;
    }
    let before = &text[..offset];
    let mut depth = 0usize;
    let mut opener = None;
    for (index, ch) in before.char_indices().rev() {
        match ch {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' => {
                if depth == 0 {
                    opener = Some(index);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let opener = opener?;
    let content = &before[opener + 1..];
    if !content.contains(":=") || !content.contains(',') {
        return None;
    }
    let start = opener + 1 + (content.len() - content.trim_start().len());
    let end = opener + 1 + content.trim_end().len();
    let (line, column) = line_column_of(text, start);
    let mut issue = Issue::syntax("did you forget parentheses around the comprehension target?");
    issue.line = line;
    issue.offset = Some(column);
    let (end_line, end_column) = line_column_of(text, end);
    issue.end_line = Some(end_line);
    issue.end_offset = Some(end_column);
    issue.text = source_line_text(text, line);
    Some(issue)
}

fn token_is_control(token: &rustpython_parser::Tok) -> bool {
    let rendered = token.to_string();
    rendered.contains("\\u{") || rendered.chars().any(|c| c.is_control())
}

fn lexical_issue(text: &str, error: &LexicalErrorType) -> Issue {
    match error {
        LexicalErrorType::StringError => unterminated_string_issue(text),
        LexicalErrorType::Eof => eof_issue(text),
        LexicalErrorType::NestingError => bracket_issue(text),
        LexicalErrorType::IndentationError => Issue::indentation(error.to_string()),
        LexicalErrorType::TabError => Issue {
            tag: ExcKind::TabError.tag(),
            ..Issue::syntax(error.to_string())
        },
        LexicalErrorType::TabsAfterSpaces => Issue {
            tag: ExcKind::TabError.tag(),
            ..Issue::syntax(error.to_string())
        },
        LexicalErrorType::UnrecognizedToken { tok } if !tok.is_ascii_graphic() => Issue::syntax(
            format!("invalid non-printable character U+{:04X}", *tok as u32),
        ),
        _ => Issue::syntax(error.to_string()),
    }
}

/// Finds the unmatched opening bracket (`Eof`) or a mismatched/unmatched
/// closing bracket. String and comment contents are skipped.
fn bracket_issue(text: &str) -> Issue {
    let scan = scan_delimiters(text);
    if let Some((close, open)) = scan.mismatch {
        return Issue::syntax(format!(
            "parenthesis '{close}' does not match opening parenthesis '{open}'"
        ));
    }
    if let Some(open) = scan.open {
        return Issue::syntax(format!("'{open}' was never closed"));
    }
    if let Some(close) = scan.unmatched_close {
        return Issue::syntax(format!("unmatched '{close}'"));
    }
    Issue::syntax("unexpected EOF while parsing")
}

fn eof_issue(text: &str) -> Issue {
    let scan = scan_delimiters(text);
    if scan.mismatch.is_some() || scan.unmatched_close.is_some() {
        return bracket_issue(text);
    }
    if let Some(open) = scan.open {
        return Issue::syntax(format!("'{open}' was never closed"));
    }
    if let Some((_, line)) = scan.unclosed_triple {
        return Issue::syntax(format!(
            "unterminated triple-quoted string literal (detected at line {line})"
        ));
    }
    if let Some((_, line)) = scan.unclosed_single {
        return Issue::syntax(format!(
            "unterminated string literal (detected at line {line})"
        ));
    }
    Issue::syntax("unexpected EOF while parsing")
}

fn unterminated_string_issue(text: &str) -> Issue {
    let scan = scan_delimiters(text);
    let line = match scan.unclosed_single {
        Some((_, line)) => line,
        None => 1 + text.matches('\n').count(),
    };
    let escaped = text.trim_end().ends_with("\\'") || text.trim_end().ends_with("\\\"");
    let mut message = format!("unterminated string literal (detected at line {line})");
    if escaped {
        message.push_str("; perhaps you escaped the end quote");
    }
    Issue::syntax(message)
}

#[derive(Default)]
struct DelimiterScan {
    open: Option<char>,
    mismatch: Option<(char, char)>,
    unmatched_close: Option<char>,
    unclosed_triple: Option<(char, usize)>,
    unclosed_single: Option<(char, usize)>,
    /// Character index of the opening quote of the first unterminated string.
    unclosed_start: Option<usize>,
    /// Whether the unterminated string was triple-quoted.
    unclosed_triple_quote: bool,
}

/// Lightweight delimiter scan used to describe lexical bracket/string errors.
fn scan_delimiters(text: &str) -> DelimiterScan {
    let chars: Vec<char> = text.chars().collect();
    let line_of = |start: usize| 1 + chars[..start].iter().filter(|&&c| c == '\n').count();
    let mut scan = DelimiterScan::default();
    let mut stack: Vec<char> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '#' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            let triple =
                index + 2 < chars.len() && chars[index + 1] == ch && chars[index + 2] == ch;
            let start = index;
            if triple {
                index += 3;
                let mut closed = false;
                while index < chars.len() {
                    if chars[index] == '\\' {
                        index += 2;
                    } else if chars[index] == ch
                        && index + 2 < chars.len()
                        && chars[index + 1] == ch
                        && chars[index + 2] == ch
                    {
                        index += 3;
                        closed = true;
                        break;
                    } else {
                        index += 1;
                    }
                }
                if !closed {
                    scan.unclosed_triple = Some((ch, line_of(start)));
                    scan.unclosed_start = Some(start);
                    scan.unclosed_triple_quote = true;
                    break;
                }
            } else {
                index += 1;
                let mut closed = false;
                while index < chars.len() {
                    if chars[index] == '\\' {
                        index += 2;
                    } else if chars[index] == ch {
                        index += 1;
                        closed = true;
                        break;
                    } else if chars[index] == '\n' {
                        break;
                    } else {
                        index += 1;
                    }
                }
                if !closed {
                    scan.unclosed_single = Some((ch, line_of(start)));
                    scan.unclosed_start = Some(start);
                    break;
                }
            }
            continue;
        }
        match ch {
            '(' | '[' | '{' => stack.push(ch),
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match stack.pop() {
                    Some(open) if open == expected => {}
                    Some(open) => {
                        scan.mismatch = Some((ch, open));
                        return scan;
                    }
                    None => {
                        scan.unmatched_close = Some(ch);
                        return scan;
                    }
                }
            }
            '\\' => index += 1,
            _ => {}
        }
        index += 1;
    }
    scan.open = stack.last().copied();
    scan
}

fn diamond_issue(text: &str, offset: rustpython_parser::text_size::TextSize) -> Option<Issue> {
    let position = byte_offset(offset);
    let line_start = line_start_of(text, position);
    let line_end = text[line_start..]
        .find('\n')
        .map_or(text.len(), |index| line_start + index);
    let line = &text[line_start..line_end];
    let diamond = line.find("<>")?;
    let start = line_start + diamond;
    let (line_number, column) = line_column_of(text, start);
    let mut issue = Issue::syntax("invalid syntax. Maybe you meant '!=' instead of '<>'?");
    issue.line = line_number;
    issue.offset = Some(column);
    issue.end_line = Some(line_number);
    issue.end_offset = Some(column + 2);
    issue.text = source_line_text(text, line_number);
    Some(issue)
}

/// Detects `except <expr> as <target>` where the target is not an identifier.
fn bad_except_target(text: &str, line_number: usize) -> Option<Issue> {
    let line = text.lines().nth(line_number.saturating_sub(1))?;
    let trimmed = line.trim_start();
    let star = trimmed.starts_with("except*")
        || trimmed.starts_with("except *")
        || trimmed.starts_with("except\t*");
    if !trimmed.starts_with("except") {
        return None;
    }
    let as_position = trimmed.find(" as ")?;
    let target_text = trimmed[as_position + 4..].trim_start();
    let target_text = target_text
        .split(':')
        .next()
        .unwrap_or(target_text)
        .trim_end();
    if target_text.is_empty() || is_identifier(target_text) {
        return None;
    }
    let kind = if target_text.contains('.') && !target_text.starts_with('(') {
        "attribute"
    } else if target_text.contains('[') && !target_text.starts_with('(') {
        "subscript"
    } else if target_text.starts_with('(') {
        "tuple"
    } else if target_text.starts_with('[') {
        "list"
    } else if target_text.starts_with('{') {
        "dict display"
    } else if target_text.starts_with('*') {
        "starred expression"
    } else {
        "literal"
    };
    let indent = line.len() - trimmed.len();
    let target_start = indent
        + as_position
        + 4
        + (trimmed[as_position + 4..].len() - trimmed[as_position + 4..].trim_start().len());
    let mut issue = Issue::syntax(format!(
        "cannot use except{} statement with {kind}",
        if star { "*" } else { "" }
    ));
    issue.line = line_number;
    issue.offset = Some(target_start + 1);
    issue.end_line = Some(line_number);
    issue.end_offset = Some(target_start + target_text.len() + 1);
    issue.text = source_line_text(text, line_number);
    Some(issue)
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_alphanumeric())
}

/// Detects a `try` statement mixing plain `except` and `except*` clauses.
/// Only consulted after a parse error (the grammar rejects the combination).
fn mixed_except_issue(text: &str) -> Option<Issue> {
    if !text.contains("except*") {
        return None;
    }
    let mut handlers: HashMap<usize, (usize, bool)> = HashMap::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        if trimmed.starts_with("try") && trimmed[3..].trim_start().starts_with(':') {
            handlers.retain(|&key, _| key < indent);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("except") {
            let star = rest.trim_start().starts_with('*');
            if let Some(&(_, previous_star)) = handlers.get(&indent) {
                if previous_star != star {
                    let keyword_len = if star {
                        trimmed.find('*').map_or(7, |position| position + 1)
                    } else {
                        6
                    };
                    let mut issue =
                        Issue::syntax("cannot have both 'except' and 'except*' on the same 'try'");
                    issue.line = index + 1;
                    issue.offset = Some(indent + 1);
                    issue.end_line = Some(index + 1);
                    issue.end_offset = Some(indent + keyword_len + 1);
                    issue.text = source_line_text(text, index + 1);
                    return Some(issue);
                }
            }
            handlers.insert(indent, (index, star));
        } else if indent == 0 {
            handlers.clear();
        }
    }
    None
}

/// `globals()['__name__']`, used to stamp `__module__` on classes and
/// functions defined by dynamic code. Frame setup reads it with a plain
/// storage lookup: CPython's `PyDict_GetItem` bypasses a `dict` subclass's
/// `__missing__`, so evaluating code with such a mapping must not run the
/// hook for `__name__`.
fn module_label(globals: i64) -> String {
    namespace_entry(globals, "__name__")
        .and_then(value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| "__main__".to_string())
}

// ---------------------------------------------------------------------------
// Source decoding (PEP 263)
// ---------------------------------------------------------------------------

fn source_text(source: i64) -> Result<String, SourceError> {
    if let Some(text) = value::as_str(source) {
        return Ok(text.to_string());
    }
    if let Some(bytes) = value::as_bytes(source) {
        return decode_source_bytes(bytes).map_err(SourceError::Syntax);
    }
    Err(SourceError::Type(format!(
        "source must be a string or bytes-like object, not '{}'",
        value::type_name(source)
    )))
}

fn decode_source_bytes(bytes: &[u8]) -> Result<String, String> {
    let mut data = bytes;
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
        data = &data[3..];
    }
    let mut encoding = "utf-8".to_string();
    for line in String::from_utf8_lossy(data).lines().take(2) {
        if let Some(cookie) = coding_cookie(line) {
            encoding = cookie;
            break;
        }
    }
    match normalize_encoding(&encoding).ok_or_else(|| format!("unknown encoding: {encoding}"))? {
        "utf-8" => {
            String::from_utf8(data.to_vec()).map_err(|_| "invalid utf-8 in source code".to_string())
        }
        "latin-1" => Ok(data.iter().map(|byte| *byte as char).collect()),
        _ => {
            if data.iter().all(|byte| *byte < 0x80) {
                Ok(data.iter().map(|byte| *byte as char).collect())
            } else {
                Err("non-ASCII byte in ASCII source".to_string())
            }
        }
    }
}

fn coding_cookie(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('#') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let index = lower.find("coding")?;
    let rest = trimmed[index + "coding".len()..].trim_start();
    let rest = rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))?;
    let rest = rest.trim_start();
    let end = rest
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.'))
        .unwrap_or(rest.len());
    (end > 0).then(|| rest[..end].to_string())
}

fn normalize_encoding(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "utf-8" | "utf8" | "utf_8" | "utf-8-sig" | "u8" => Some("utf-8"),
        "latin-1" | "latin1" | "latin_1" | "latin" | "iso-8859-1" | "iso8859-1" | "iso_8859_1"
        | "8859" | "cp819" | "l1" | "iso-ir-100" => Some("latin-1"),
        "ascii" | "us-ascii" | "646" => Some("ascii"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Compiled unit registry and code objects
// ---------------------------------------------------------------------------

/// Compiler flags of the `__future__` features (`CO_FUTURE_*`).
const FUTURE_FLAGS_MASK: i64 = 0x01FE_0000;

/// Compiler flag of one `__future__` feature name.
fn future_feature_flag(name: &str) -> Option<i64> {
    Some(match name {
        "division" => 0x0002_0000,
        "absolute_import" => 0x0004_0000,
        "with_statement" => 0x0008_0000,
        "print_function" => 0x0010_0000,
        "unicode_literals" => 0x0020_0000,
        "barry_as_FLUFL" => 0x0040_0000,
        "generator_stop" => 0x0080_0000,
        "annotations" => 0x0100_0000,
        _ => return None,
    })
}

/// `CO_FUTURE_*` bits enabled by module-level `from __future__ import ...`.
fn module_future_flags(module: &ast::Mod) -> i64 {
    fn visit(body: &[ast::Stmt], flags: &mut i64) {
        for statement in body {
            let ast::Stmt::ImportFrom(import) = statement else {
                continue;
            };
            if import.level.as_ref().map_or(0, |level| level.to_u32()) != 0
                || import
                    .module
                    .as_ref()
                    .is_none_or(|name| name.as_str() != "__future__")
            {
                continue;
            }
            for alias in &import.names {
                if let Some(flag) = future_feature_flag(alias.name.as_str()) {
                    *flags |= flag;
                }
            }
        }
    }
    let mut flags = 0;
    match module {
        ast::Mod::Module(module) => visit(&module.body, &mut flags),
        ast::Mod::Interactive(module) => visit(&module.body, &mut flags),
        _ => {}
    }
    flags
}

fn store_unit(unit: Unit) -> i64 {
    let flags = (unit.flags & FUTURE_FLAGS_MASK) | module_future_flags(&unit.module);
    let code = value::code_new(value::CodeState {
        name: "<module>".to_string(),
        qualname: "<module>".to_string(),
        filename: unit.filename.clone(),
        first_line: unit.first_line,
        argcount: 0,
        posonlyargcount: 0,
        kwonlyargcount: 0,
        // CPython module code carries no CO_NEWLOCALS; the runtime adds no
        // bits of its own so `co_flags` reflects `__future__` imports exactly.
        flags: flags as u32,
        nlocals: 0,
        varnames: Vec::new(),
        source: Some(unit.source.clone()),
        freevars: None,
        body: None,
    });
    let root = heap::root_values(std::slice::from_ref(&code));
    let mut units = units_lock();
    let id = units.units.len();
    units.units.push(Arc::new(unit));
    units.by_code.insert(code, id);
    units.roots.push(root);
    code
}

/// Stores `unit` unless an identical compilation already produced a code
/// object, in which case that object is reused (see [`CompileKey`]).
fn store_unit_cached(unit: Unit, key: Option<CompileKey>) -> i64 {
    if let Some(key) = &key {
        if let Some(code) = units_lock().by_key.get(key) {
            return *code;
        }
    }
    let code = store_unit(unit);
    if let Some(key) = key {
        units_lock().by_key.insert(key, code);
    }
    code
}

fn unit_for_code(code: i64) -> Option<Arc<Unit>> {
    {
        let units = units_lock();
        if let Some(&id) = units.by_code.get(&code) {
            return units.units.get(id).cloned();
        }
    }
    // A code object produced by `CodeType.replace()` is a fresh value that is
    // not in the table. `compile()` records the source on the code object, so
    // the replacement can be matched back to the unit it was derived from and
    // then registered, making every later `exec`/`eval` of it hit the fast
    // path. Generated code objects carry no source and stay unmapped.
    let state = value::as_code(code)?;
    let source = state.source.as_ref()?;
    let (id, unit) = {
        let units = units_lock();
        let mut first = None;
        let mut exact = None;
        for (index, unit) in units.units.iter().enumerate() {
            if unit.source != *source {
                continue;
            }
            if first.is_none() {
                first = Some(index);
            }
            if unit.filename == state.filename && unit.first_line == state.first_line {
                exact = Some(index);
                break;
            }
        }
        let id = exact.or(first)?;
        (id, units.units.get(id)?.clone())
    };
    // Map the replacement through the public alias entry so the table and the
    // process-lifetime root are updated in one place. Every stored unit has at
    // least its primary code object mapped, so an original is available.
    let original = {
        let units = units_lock();
        units
            .by_code
            .iter()
            .find_map(|(&candidate, &index)| (index == id).then_some(candidate))
    };
    let original = original?;
    register_code_alias(code, original);
    Some(unit)
}

/// Maps a replacement code object (`code.replace(...)`) to the unit of the
/// code object it was derived from.
///
/// `compile()` results are registered directly; a replacement is a new value
/// with the same source metadata, so callers that know the original code
/// object register the alias here. The alias is kept alive for the process
/// lifetime, like every registered unit code. Unknown originals are ignored.
pub(crate) fn register_code_alias(alias: i64, original: i64) {
    if alias == original || value::as_code(alias).is_none() {
        return;
    }
    let id = {
        let units = units_lock();
        units.by_code.get(&original).copied()
    };
    let Some(id) = id else {
        return;
    };
    let root = heap::root_values(std::slice::from_ref(&alias));
    let mut units = units_lock();
    match units.by_code.entry(alias) {
        std::collections::hash_map::Entry::Occupied(_) => heap::release_roots(root),
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(id);
            units.roots.push(root);
        }
    }
}

// ---------------------------------------------------------------------------
// Function body registry
// ---------------------------------------------------------------------------

fn register_def(
    def: DynDef,
    name: String,
    filename: String,
    source: Arc<String>,
    templates: Arc<Vec<TemplateString>>,
    slot_names: Vec<String>,
    hidden: usize,
) -> usize {
    let mut defs = defs_lock();
    defs.push(Arc::new(RegisteredDef {
        def,
        name,
        filename,
        source,
        templates,
        slot_names,
        hidden,
    }));
    defs.len() - 1
}

/// Shared entry point of every runtime-compiled function.
///
/// The runtime keyword binder passes the hidden prefix (tagged body id,
/// globals, captured environments) followed by one bound value per declared
/// parameter. The body id recovers the AST from [`DEFS`]; the remaining slots
/// become the function's locals.
extern "C" fn dyn_full_entry(argv: *const i64) -> i64 {
    if argv.is_null() {
        return value::NONE;
    }
    // SAFETY: the binder always passes the full slot vector for the signature
    // attached to the function value; slot 0 is the tagged body id.
    let id_value = unsafe { *argv };
    let Some(id) = value::as_integer(id_value) else {
        return exc::raise_with_message(
            ExcKind::RuntimeError.tag(),
            "runtime-compiled function has a corrupt identity slot",
        );
    };
    let entry = {
        let defs = defs_lock();
        defs.get(id as usize).cloned()
    };
    let Some(entry) = entry else {
        return exc::raise_with_message(
            ExcKind::RuntimeError.tag(),
            "runtime-compiled function body is no longer registered",
        );
    };
    let slots = entry.hidden + entry.slot_names.len();
    // SAFETY: the binder produced exactly `slots` values (signature length).
    let all = unsafe { std::slice::from_raw_parts(argv, slots) };
    run_registered(&entry, all)
}

fn run_registered(entry: &RegisteredDef, all: &[i64]) -> i64 {
    let globals_ns = all[1];
    let env_count = entry.hidden.saturating_sub(2);
    let envs = all[2..2 + env_count].to_vec();
    let params = &all[entry.hidden..];
    let locals = value::dict_new(Vec::new());
    let mut interp = Interp::new(
        globals_ns,
        locals,
        None,
        (envs, None),
        entry.filename.clone(),
        false,
        entry.templates.clone(),
    );
    interp.source = entry.source.clone();
    interp.frame_name = entry.name.clone();
    for (name, item) in entry.slot_names.iter().zip(params) {
        interp.set_local(name, *item);
    }
    interp.receiver = params.first().copied().unwrap_or(value::NONE);
    match &entry.def {
        DynDef::Function { body, .. } => match interp.exec_stmts(body) {
            Ok(()) => value::NONE,
            Err(Flow::Return(result)) => result,
            Err(_) => value::NONE,
        },
        DynDef::Lambda { body, .. } => {
            interp.note_location(body.range().start());
            match interp.eval(body) {
                Ok(result) | Err(Flow::Return(result)) => result,
                Err(_) => value::NONE,
            }
        }
        DynDef::GenExp { .. } => {
            // Generator expressions are resumed through [`genexp_entry`], never
            // through the function binder.
            let _ =
                exc::raise_with_message(exc::RUNTIME_ERROR, "generator expression is not callable");
            value::NONE
        }
    }
}

// ---------------------------------------------------------------------------
// Evaluator
// ---------------------------------------------------------------------------

/// Comprehension output shape.
enum CompKind {
    List(ast::Expr),
    Set(ast::Expr),
    Dict(ast::Expr, ast::Expr),
}

/// Kind of activation a runtime-compiled unit runs as. CPython exposes a live
/// namespace for module and class frames, a snapshot for function frames, and
/// keeps generator/comprehension frames separate from their enclosing scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterpScope {
    Module,
    Class,
    Function,
    Comprehension,
}

/// The `name` keyword of a pending `ModuleNotFoundError`.
///
/// `_handle_fromlist` distinguishes "the requested submodule is absent"
/// (converted to `ImportError: cannot import name ...`) from "something the
/// submodule imports is absent" (propagated as-is) by comparing `e.name` with
/// the dotted name it requested; this reads the same attribute off the raised
/// exception.
fn missing_module_name(exception: i64) -> Option<String> {
    value::exception_data(exception)?
        .keywords
        .iter()
        .find(|(key, _)| key.as_str() == "name")
        .and_then(|(_, item)| value::as_str(*item))
        .map(str::to_string)
}

/// One evaluator activation over a namespace.
struct Interp {
    globals: i64,
    locals: i64,
    /// Whether this activation is a module body, a class body, a function body
    /// or a comprehension scope.
    scope: InterpScope,
    /// Namespace assignment expressions inside a comprehension bind into. For
    /// every other activation this is `locals`; a comprehension inherits the
    /// nearest enclosing non-comprehension namespace (PEP 572).
    walrus: i64,
    /// Builtins namespace of this frame: `globals["__builtins__"]` when the
    /// caller supplied one, else `NONE` for the process-wide builtins module.
    builtins: i64,
    /// Module key mirrored into the global store and its `globals()` view when
    /// the caller supplied no explicit namespace. `None` for explicit dicts and
    /// for function bodies.
    module: Option<String>,
    /// Captured lexical environments, innermost first.
    captures: Vec<i64>,
    handled: Vec<i64>,
    #[allow(dead_code)]
    filename: String,
    single: bool,
    last_value: i64,
    global_names: Vec<String>,
    nonlocal_names: Vec<String>,
    /// First bound parameter of the running runtime-compiled method. Zero-arg
    /// `super()` uses it as `__self__`; `NONE` outside a method body.
    receiver: i64,
    /// Class-body cells (`__class__`, `__classdict__`). CPython keeps these in
    /// cells, not in the class namespace: the body itself cannot read them, but
    /// functions and comprehensions defined in the body can. `Some` only for a
    /// class-body activation.
    cells: Option<i64>,
    /// PEP 750 template literals of the running unit; placeholder `Name`
    /// expressions resolve through this table.
    templates: Arc<Vec<TemplateString>>,
    /// Source text of the running unit, used to map AST ranges to lines for
    /// tracebacks. Empty when the caller had no source (some synthetic
    /// activations).
    source: Arc<String>,
    /// CPython-style frame name reported for raises in this activation
    /// (`<module>`, `<lambda>`, a function name).
    frame_name: String,
    _location: LocationGuard,
    roots: Roots,
}

/// Ends the source position that an interpreter publishes: the caller's own
/// position counts again.
struct LocationGuard(exc::Location);

impl Drop for LocationGuard {
    fn drop(&mut self) {
        exc::restore_location(self.0);
    }
}

impl Interp {
    fn new(
        globals_ns: i64,
        locals_ns: i64,
        module: Option<String>,
        environment: (Vec<i64>, Option<i64>),
        filename: String,
        single: bool,
        templates: Arc<Vec<TemplateString>>,
    ) -> Interp {
        let (captures, cells) = environment;
        let mut roots = Roots::new();
        roots.push(globals_ns);
        roots.push(locals_ns);
        for env in captures.iter().chain(cells.iter()) {
            roots.push(*env);
        }
        Interp {
            globals: globals_ns,
            locals: locals_ns,
            scope: InterpScope::Function,
            walrus: locals_ns,
            builtins: builtins_namespace(globals_ns),
            module,
            captures,
            handled: Vec::new(),
            filename,
            single,
            last_value: value::NONE,
            global_names: Vec::new(),
            nonlocal_names: Vec::new(),
            receiver: value::NONE,
            templates,
            source: Arc::new(String::new()),
            frame_name: "<module>".to_string(),
            _location: LocationGuard(exc::save_location()),
            cells,
            roots,
        }
    }

    /// Environments a nested scope closes over, innermost first.
    ///
    /// A class body is not a closure in CPython: names bound in its namespace
    /// are invisible to functions and comprehensions defined there. Its cells
    /// (`__class__`, `__classdict__`) are visible instead, and come before the
    /// enclosing scopes so a class's own cell wins over an outer class's cell.
    fn environment(&self) -> Vec<i64> {
        let mut envs = Vec::with_capacity(self.captures.len() + 2);
        if self.cells.is_none() {
            envs.push(self.locals);
        }
        if let Some(cells) = self.cells {
            envs.push(cells);
        }
        envs.extend_from_slice(&self.captures);
        envs
    }

    /// The namespace an assignment expression in a nested comprehension binds
    /// into: the enclosing function's namespace, never a comprehension's own.
    fn walrus_target(&self) -> i64 {
        if self.scope == InterpScope::Comprehension {
            self.walrus
        } else {
            self.locals
        }
    }

    /// Frames CPython treats as having a live local mapping (module and class
    /// bodies); function and comprehension frames expose a snapshot instead.
    fn has_live_locals(&self) -> bool {
        matches!(self.scope, InterpScope::Module | InterpScope::Class)
    }

    /// Namespaces a nested `exec(source)` / `eval(source)` with no explicit
    /// arguments observes: this activation's globals and (for function-like
    /// frames) a snapshot of its locals. A snapshot keeps `exec` bindings from
    /// writing back into the evaluator's local mapping, matching CPython's
    /// fast-local behaviour.
    fn nested_namespaces(&self) -> (i64, i64, Option<String>) {
        let locals = if self.has_live_locals() {
            self.locals
        } else {
            snapshot_dict(self.locals)
        };
        (self.globals, locals, self.module.clone())
    }

    fn lookup(&mut self, name: &str) -> Option<i64> {
        if let Some(item) = namespace_lookup(self.locals, name) {
            return Some(item);
        }
        for env in &self.captures {
            if let Some(item) = dict_lookup(*env, name) {
                return Some(item);
            }
        }
        if let Some(item) = namespace_lookup(self.globals, name) {
            return Some(item);
        }
        // An explicit `__builtins__` namespace replaces the builtins module
        // entirely, exactly like CPython's frame `f_builtins`.
        if self.builtins != value::NONE {
            let item = namespace_lookup(self.builtins, name);
            if exc::pending() {
                exc::clear();
            }
            return item;
        }
        let item = modules::module_get_by_name("builtins", name);
        if exc::pending() {
            // A miss in the builtins module is an `AttributeError`; anything
            // else is a real failure while resolving the builtin name.
            exc::clear();
            return None;
        }
        Some(item)
    }

    fn bind(&mut self, name: &str, item: i64) {
        self.roots.push(item);
        if self.global_names.iter().any(|candidate| candidate == name) {
            let _ = namespace_set(self.globals, &mut self.roots, name, item);
            self.mirror(name, item);
        } else if self
            .nonlocal_names
            .iter()
            .any(|candidate| candidate == name)
            && !self.captures.is_empty()
        {
            let target = self.captures[0];
            let _ = dict_set_str(target, &mut self.roots, name, item);
        } else {
            let _ = namespace_set(self.locals, &mut self.roots, name, item);
            self.mirror(name, item);
        }
    }

    /// Publishes a binding into the caller's module store and its `globals()`
    /// view when this activation mirrors the module namespace.
    fn mirror(&mut self, name: &str, item: i64) {
        if let Some(module) = &self.module {
            globals::set(module, name, item);
            globals::set_in_view(module, name, item);
        }
    }

    /// Binds a parameter slot without global mirroring.
    fn set_local(&mut self, name: &str, item: i64) {
        self.roots.push(item);
        let _ = dict_set_str(self.locals, &mut self.roots, name, item);
    }

    // -- statements -------------------------------------------------------

    fn exec_stmts(&mut self, body: &[ast::Stmt]) -> ExecResult {
        for stmt in body {
            let mark = self.roots.mark();
            let result = self.exec_stmt(stmt);
            self.roots.truncate(mark);
            result?;
        }
        Ok(())
    }

    /// Publishes this activation's current source location for exception
    /// tracebacks: the file, the CPython-style frame name and the line of the
    /// statement about to run. Generated code does the same through
    /// `hydro_set_file`/`hydro_set_line`; the interpreter has no such prelude.
    fn note_location(&self, start: TextSize) {
        if self.source.is_empty() {
            return;
        }
        let (line, _) = line_column_of(&self.source, byte_offset(start));
        exc::set_synthetic_location(&self.filename, &self.frame_name, line as u32);
    }

    /// Records one class-body annotation in the namespace's ordered
    /// `__annotations__` mapping.
    ///
    /// The mapping is created on the first annotated assignment, exactly as
    /// CPython does, and lives in the class namespace so class creation copies
    /// it onto the class. Only `Name` targets are annotated; attribute and
    /// subscript targets (`self.x: int`) never enter the mapping. The
    /// annotation expression is evaluated in the class-body scope; a form the
    /// evaluator cannot evaluate records `NONE` instead of failing the class
    /// definition (runtime dataclass construction only needs the field order
    /// and the `KW_ONLY` sentinel, which is a plain attribute read).
    fn record_class_annotation(&mut self, node: &ast::StmtAnnAssign) -> ExecResult {
        if self.scope != InterpScope::Class {
            return Ok(());
        }
        let ast::Expr::Name(name) = &*node.target else {
            return Ok(());
        };
        let annotations = match dict_lookup(self.locals, "__annotations__") {
            Some(existing) => existing,
            None => {
                let annotations = value::dict_new(Vec::new());
                self.roots.push(annotations);
                let _ = dict_set_str(self.locals, &mut self.roots, "__annotations__", annotations);
                annotations
            }
        };
        self.roots.push(annotations);
        let annotation = match self.eval(&node.annotation) {
            Ok(item) => item,
            Err(Flow::Raise) => {
                exc::clear();
                value::NONE
            }
            Err(_) => value::NONE,
        };
        self.roots.push(annotation);
        let key = value::str_alloc(name.id.to_string());
        self.roots.push(key);
        let _ = container::dict_set(annotations, key, annotation);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        Ok(())
    }

    fn exec_stmt(&mut self, stmt: &ast::Stmt) -> ExecResult {
        self.note_location(stmt.range().start());
        match stmt {
            ast::Stmt::Expr(node) => {
                let item = self.eval(&node.value)?;
                if self.single {
                    // CPython's interactive/`single` mode compiles an
                    // expression statement to `PRINT_EXPR`, which calls
                    // `sys.displayhook(value)` -- for every expression,
                    // `None` included. The hook is resolved on each call, so
                    // a program that rebinds `sys.displayhook` (or redirects
                    // the `sys.stdout` the default hook writes through, as
                    // doctest's capture does) observes its own setting.
                    self.roots.push(item);
                    let hook = modules::module_get_by_name("sys", "displayhook");
                    if exc::pending() {
                        return Err(Flow::Raise);
                    }
                    let hook_roots = heap::root_values(std::slice::from_ref(&hook));
                    let arguments = [item];
                    let _ = runtime_builtins::call(hook, 1, arguments.as_ptr());
                    heap::release_roots(hook_roots);
                    if exc::pending() {
                        return Err(Flow::Raise);
                    }
                    self.last_value = item;
                }
                Ok(())
            }
            ast::Stmt::Assign(node) => {
                let item = self.eval(&node.value)?;
                self.roots.push(item);
                for target in &node.targets {
                    self.assign(target, item)?;
                }
                Ok(())
            }
            ast::Stmt::AugAssign(node) => self.exec_aug_assign(node),
            ast::Stmt::AnnAssign(node) => {
                if let Some(item) = &node.value {
                    let evaluated = self.eval(item)?;
                    self.roots.push(evaluated);
                    self.assign(&node.target, evaluated)?;
                }
                // CPython evaluates the annotation after the assigned value;
                // class bodies collect it in `__annotations__`.
                self.record_class_annotation(node)?;
                Ok(())
            }
            ast::Stmt::Return(node) => {
                let item = match &node.value {
                    Some(expression) => self.eval(expression)?,
                    None => value::NONE,
                };
                Err(Flow::Return(item))
            }
            ast::Stmt::Pass(_) => Ok(()),
            ast::Stmt::Break(_) => Err(Flow::Break),
            ast::Stmt::Continue(_) => Err(Flow::Continue),
            ast::Stmt::If(node) => {
                let test = self.eval(&node.test)?;
                if value::truthy(test) {
                    self.exec_stmts(&node.body)
                } else {
                    self.exec_stmts(&node.orelse)
                }
            }
            ast::Stmt::While(node) => self.exec_while(node),
            ast::Stmt::For(node) => self.exec_for(node),
            ast::Stmt::FunctionDef(node) => {
                let def = DynDef::Function {
                    args: (*node.args).clone(),
                    body: node.body.clone(),
                };
                let function = self.make_function(
                    def,
                    node.name.to_string(),
                    &node.args,
                    &node.decorator_list,
                    false,
                )?;
                self.bind(&node.name, function);
                Ok(())
            }
            ast::Stmt::AsyncFunctionDef(node) => {
                // An `async def` is an ordinary function value carrying
                // `FUNCTION_FLAG_ASYNC`; the shared binder then turns a call
                // into a lazy coroutine fiber, exactly as for generated code.
                let def = DynDef::Function {
                    args: (*node.args).clone(),
                    body: node.body.clone(),
                };
                let function = self.make_function(
                    def,
                    node.name.to_string(),
                    &node.args,
                    &node.decorator_list,
                    true,
                )?;
                self.bind(&node.name, function);
                Ok(())
            }
            ast::Stmt::ClassDef(node) => self.exec_class(node),
            ast::Stmt::Import(node) => {
                for alias in &node.names {
                    let name = alias.name.to_string();
                    let module = self.import_module(&name)?;
                    match &alias.asname {
                        None => {
                            let root = name.split('.').next().unwrap_or(name.as_str());
                            self.bind(root, module);
                        }
                        Some(binding) => {
                            let mut current = module;
                            for part in name.split('.').skip(1) {
                                self.roots.push(current);
                                current = methods::getattr(current, part.as_ptr(), part.len());
                                if exc::pending() {
                                    return Err(Flow::Raise);
                                }
                            }
                            self.bind(binding, current);
                        }
                    }
                }
                Ok(())
            }
            ast::Stmt::ImportFrom(node) => self.exec_import_from(node),
            ast::Stmt::Global(node) => {
                self.global_names
                    .extend(node.names.iter().map(|name| name.to_string()));
                Ok(())
            }
            ast::Stmt::Nonlocal(node) => {
                self.nonlocal_names
                    .extend(node.names.iter().map(|name| name.to_string()));
                Ok(())
            }
            ast::Stmt::Delete(node) => {
                for target in &node.targets {
                    self.delete_target(target)?;
                }
                Ok(())
            }
            ast::Stmt::Assert(node) => {
                let test = self.eval(&node.test)?;
                if value::truthy(test) {
                    return Ok(());
                }
                let message = match &node.msg {
                    Some(expression) => {
                        let item = self.eval(expression)?;
                        value::as_str(item)
                            .map(str::to_string)
                            .unwrap_or_else(|| value::repr(item))
                    }
                    None => String::new(),
                };
                Err(raise_tag(ExcKind::AssertionError, &message))
            }
            ast::Stmt::Raise(node) => self.exec_raise(node),
            ast::Stmt::Try(node) => {
                self.exec_try(&node.body, &node.handlers, &node.orelse, &node.finalbody)
            }
            ast::Stmt::With(node) => self.exec_with(&node.items, &node.body),
            ast::Stmt::AsyncFor(node) => self.exec_async_for(node),
            ast::Stmt::AsyncWith(node) => self.exec_async_with(&node.items, &node.body),
            ast::Stmt::Match(node) => self.exec_match(node),
            ast::Stmt::TryStar(_) => Err(raise_tag(
                ExcKind::NotImplementedError,
                "except* inside runtime-compiled source",
            )),
            ast::Stmt::TypeAlias(node) => {
                // PEP 695: bind a real `typing.TypeAliasType` through the
                // same runtime helper the static lowering uses. Type
                // parameters are not reified here yet; the value expression is
                // evaluated eagerly, like Hydro's static compilation.
                let ast::Expr::Name(target) = node.name.as_ref() else {
                    return Err(raise_tag(
                        ExcKind::SyntaxError,
                        "type alias name must be a simple name",
                    ));
                };
                let value = self.eval(&node.value)?;
                self.roots.push(value);
                let name_value = value::str_alloc(target.id.to_string());
                self.roots.push(name_value);
                let type_params = value::tuple_new(Vec::new());
                self.roots.push(type_params);
                let module_value = value::str_alloc(module_label(self.globals));
                self.roots.push(module_value);
                let alias = crate::modules::typing::call(
                    "_type_alias_new",
                    &[name_value, value, type_params, module_value],
                );
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(alias);
                self.bind(target.id.as_str(), alias);
                Ok(())
            }
        }
    }

    fn exec_while(&mut self, node: &ast::StmtWhile) -> ExecResult {
        let mut broke = false;
        loop {
            let test = self.eval(&node.test)?;
            if !value::truthy(test) {
                break;
            }
            match self.exec_stmts(&node.body) {
                Ok(()) => {}
                Err(Flow::Break) => {
                    broke = true;
                    break;
                }
                Err(Flow::Continue) => continue,
                Err(other) => return Err(other),
            }
        }
        if broke || node.orelse.is_empty() {
            Ok(())
        } else {
            self.exec_stmts(&node.orelse)
        }
    }

    fn exec_for(&mut self, node: &ast::StmtFor) -> ExecResult {
        let iterable = self.eval(&node.iter)?;
        self.roots.push(iterable);
        let iterator = iter::iter_new(iterable);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        self.roots.push(iterator);
        let mut broke = false;
        while let Some(item) = self.next_item(iterator)? {
            self.assign(&node.target, item)?;
            match self.exec_stmts(&node.body) {
                Ok(()) => {}
                Err(Flow::Break) => {
                    broke = true;
                    break;
                }
                Err(Flow::Continue) => continue,
                Err(other) => return Err(other),
            }
        }
        if broke || node.orelse.is_empty() {
            Ok(())
        } else {
            self.exec_stmts(&node.orelse)
        }
    }

    fn exec_aug_assign(&mut self, node: &ast::StmtAugAssign) -> ExecResult {
        let code = binop_code(node.op);
        match &*node.target {
            ast::Expr::Name(name) => {
                let Some(current) = self.lookup(&name.id) else {
                    return Err(raise_tag(
                        ExcKind::NameError,
                        &format!("name '{}' is not defined", name.id),
                    ));
                };
                self.roots.push(current);
                let right = self.eval(&node.value)?;
                self.roots.push(right);
                let result = ops::binop(code, current, right);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(result);
                self.bind(&name.id, result);
                Ok(())
            }
            ast::Expr::Attribute(attribute) => {
                let object = self.eval(&attribute.value)?;
                self.roots.push(object);
                let current =
                    methods::getattr(object, attribute.attr.as_ptr(), attribute.attr.len());
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(current);
                let right = self.eval(&node.value)?;
                self.roots.push(right);
                let result = ops::binop(code, current, right);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(result);
                let _ = methods::setattr(
                    object,
                    attribute.attr.as_ptr(),
                    attribute.attr.len(),
                    result,
                );
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(())
            }
            ast::Expr::Subscript(subscript) => {
                let object = self.eval(&subscript.value)?;
                self.roots.push(object);
                let current = self.subscript(object, &subscript.slice)?;
                self.roots.push(current);
                let right = self.eval(&node.value)?;
                self.roots.push(right);
                let result = ops::binop(code, current, right);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(result);
                let index = self.subscript_index(object, &subscript.slice)?;
                let _ = container::subscript_set(object, index, result);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(())
            }
            _ => Err(raise_tag(
                ExcKind::NotImplementedError,
                "augmented assignment to this target",
            )),
        }
    }

    fn exec_raise(&mut self, node: &ast::StmtRaise) -> ExecResult {
        let mut raised = match &node.exc {
            Some(expression) => self.eval(expression)?,
            // A bare `raise` re-raises the exception active in this frame. A
            // helper function called from an `except` arm has no local handler
            // list of its own, so fall back to the exported process-wide stack
            // (`sys.exc_info`'s view) before declaring there is nothing to
            // re-raise.
            None => match self.handled.last().copied() {
                Some(item) if item != value::NONE => item,
                _ => {
                    let active = exc::handled_value();
                    if active != value::NONE {
                        active
                    } else {
                        return Err(raise_tag(
                            ExcKind::RuntimeError,
                            "No active exception to reraise",
                        ));
                    }
                }
            },
        };
        self.roots.push(raised);
        if value::as_class(raised).is_some() {
            raised = runtime_builtins::call(raised, 0, std::ptr::null());
            if exc::pending() {
                return Err(Flow::Raise);
            }
            self.roots.push(raised);
        }
        let cause = match &node.cause {
            Some(expression) => {
                let item = self.eval(expression)?;
                self.roots.push(item);
                Some(item)
            }
            None => None,
        };
        match cause {
            Some(cause) => abi::hydro_raise_value_from(raised, cause),
            None => abi::hydro_raise_value(raised),
        };
        Err(Flow::Raise)
    }

    fn exec_try(
        &mut self,
        body: &[ast::Stmt],
        handlers: &[ast::ExceptHandler],
        orelse: &[ast::Stmt],
        finalbody: &[ast::Stmt],
    ) -> ExecResult {
        // The process-wide handled-exception stack (the one `sys.exc_info()`
        // and traceback printing read) starts this statement at `outer_depth`;
        // every context this handler opens is truncated or popped before the
        // statement completes. The evaluator keeps its own `handled` list for
        // bare-`raise` context selection, kept in step with the global stack.
        let outer_depth = abi::hydro_exc_handler_depth();
        let mut result = self.exec_stmts(body);
        let mut dispatch = matches!(result, Err(Flow::Raise));
        if result.is_ok() && !orelse.is_empty() {
            result = self.exec_stmts(orelse);
            dispatch = false;
        }
        if dispatch && !handlers.is_empty() {
            let pending = abi::hydro_exc_value();
            self.roots.push(pending);
            abi::hydro_exc_clear();
            abi::hydro_exc_handler_truncate(outer_depth);
            let mut matched = false;
            let mut matcher_failed = false;
            for handler in handlers {
                let ast::ExceptHandler::ExceptHandler(handler) = handler;
                let catches = match &handler.type_ {
                    None => true,
                    Some(expression) => match self.eval(expression) {
                        Ok(matcher) => {
                            self.roots.push(matcher);
                            abi::hydro_exc_matches_value(pending, matcher) != 0
                        }
                        Err(Flow::Raise) => {
                            matcher_failed = true;
                            false
                        }
                        Err(other) => {
                            result = Err(other);
                            matcher_failed = true;
                            false
                        }
                    },
                };
                if matcher_failed {
                    break;
                }
                if catches {
                    if let Some(binding) = &handler.name {
                        self.bind(binding, pending);
                    }
                    // The arm's body sees the caught exception as the active
                    // handler for `sys.exc_info()`, `sys.exception()`, implicit
                    // chaining and bare `raise`. Push at catch time so the
                    // handling traceback is materialised in the catching frame.
                    self.handled.push(pending);
                    abi::hydro_exc_handler_push(pending);
                    let arm = self.exec_stmts(&handler.body);
                    self.handled.pop();
                    abi::hydro_exc_handler_truncate(outer_depth);
                    result = arm;
                    matched = true;
                    break;
                }
            }
            if matcher_failed {
                result = Err(Flow::Raise);
            } else if !matched {
                abi::hydro_raise_value(pending);
                result = Err(Flow::Raise);
            }
        }
        if finalbody.is_empty() {
            return result;
        }
        let in_flight = matches!(result, Err(Flow::Raise));
        let parked = if in_flight {
            let item = abi::hydro_exc_value();
            self.roots.push(item);
            abi::hydro_exc_clear();
            item
        } else {
            value::NONE
        };
        if let Err(Flow::Return(payload)) = result {
            self.roots.push(payload);
        }
        // `finally` runs with a fresh context: any handler opened by the body
        // or by an arm is gone, and an in-flight exception becomes the active
        // handler (a `None` marker for the normal path, which `handled()`
        // skips when selecting the outer context). Bare `raise` inside the
        // `finally` body re-raises the parked exception.
        abi::hydro_exc_handler_truncate(outer_depth);
        abi::hydro_exc_handler_push(parked);
        if in_flight {
            self.handled.push(parked);
        }
        let finally_result = self.exec_stmts(finalbody);
        if in_flight {
            self.handled.pop();
        }
        abi::hydro_exc_handler_truncate(outer_depth);
        match finally_result {
            Ok(()) => {
                if in_flight {
                    abi::hydro_raise_value(parked);
                    Err(Flow::Raise)
                } else {
                    result
                }
            }
            Err(other) => Err(other),
        }
    }

    fn exec_with(&mut self, items: &[ast::WithItem], body: &[ast::Stmt]) -> ExecResult {
        let mut managers: Vec<i64> = Vec::new();
        let mut result: ExecResult = Ok(());
        for item in items {
            let manager = match self.eval(&item.context_expr) {
                Ok(item) => item,
                Err(flow) => {
                    result = Err(flow);
                    break;
                }
            };
            self.roots.push(manager);
            managers.push(manager);
            let entered = methods::call(
                manager,
                b"__enter__".as_ptr(),
                "__enter__".len(),
                0,
                std::ptr::null(),
            );
            if exc::pending() {
                result = Err(Flow::Raise);
                break;
            }
            self.roots.push(entered);
            if let Some(target) = &item.optional_vars {
                if let Err(flow) = self.assign(target, entered) {
                    result = Err(flow);
                    break;
                }
            }
        }
        if result.is_ok() {
            result = self.exec_stmts(body);
        }
        let mut exception = None;
        if matches!(result, Err(Flow::Raise)) {
            let item = abi::hydro_exc_value();
            self.roots.push(item);
            abi::hydro_exc_clear();
            exception = Some(item);
        }
        let mut suppressed = false;
        let mut exit_raised = false;
        for manager in managers.iter().rev() {
            let (type_value, value_value) = match exception {
                Some(item) => (value::type_class(item), item),
                None => (value::NONE, value::NONE),
            };
            let mut args = [type_value, value_value, value::NONE];
            let outcome = methods::call(
                *manager,
                b"__exit__".as_ptr(),
                "__exit__".len(),
                3,
                args.as_mut_ptr(),
            );
            if exc::pending() {
                exit_raised = true;
                break;
            }
            if exception.is_some() && value::truthy(outcome) {
                suppressed = true;
            }
        }
        if exit_raised {
            return Err(Flow::Raise);
        }
        if exception.is_some() {
            if suppressed {
                return Ok(());
            }
            let item = exception.unwrap_or(value::NONE);
            abi::hydro_raise_value(item);
            return Err(Flow::Raise);
        }
        result
    }

    fn exec_async_for(&mut self, node: &ast::StmtAsyncFor) -> ExecResult {
        let iterable = self.eval(&node.iter)?;
        self.roots.push(iterable);
        let iterator = methods::call(
            iterable,
            b"__aiter__".as_ptr(),
            "__aiter__".len(),
            0,
            std::ptr::null(),
        );
        if exc::pending() {
            return Err(Flow::Raise);
        }
        self.roots.push(iterator);
        let mut broke = false;
        while let Some(item) = self.next_async_item(iterator)? {
            self.roots.push(item);
            self.assign(&node.target, item)?;
            match self.exec_stmts(&node.body) {
                Ok(()) => {}
                Err(Flow::Break) => {
                    broke = true;
                    break;
                }
                Err(Flow::Continue) => continue,
                Err(other) => return Err(other),
            }
        }
        if broke || node.orelse.is_empty() {
            Ok(())
        } else {
            self.exec_stmts(&node.orelse)
        }
    }

    /// Advances one async iterator by awaiting `__anext__()`.
    ///
    /// `StopAsyncIteration` ends the iteration; every other pending exception
    /// propagates. The returned item is unrooted, like [`Self::next_item`].
    fn next_async_item(&mut self, iterator: i64) -> Result<Option<i64>, Flow> {
        let awaitable = methods::call(
            iterator,
            b"__anext__".as_ptr(),
            "__anext__".len(),
            0,
            std::ptr::null(),
        );
        if exc::pending() {
            if exc::pending_tag() == ExcKind::StopAsyncIteration.tag() as i64 {
                exc::clear();
                return Ok(None);
            }
            return Err(Flow::Raise);
        }
        self.roots.push(awaitable);
        let item = fiber::await_value(awaitable);
        if exc::pending() {
            if exc::pending_tag() == ExcKind::StopAsyncIteration.tag() as i64 {
                exc::clear();
                return Ok(None);
            }
            return Err(Flow::Raise);
        }
        Ok(Some(item))
    }

    fn exec_async_with(&mut self, items: &[ast::WithItem], body: &[ast::Stmt]) -> ExecResult {
        let mut managers: Vec<i64> = Vec::new();
        let mut result: ExecResult = Ok(());
        for item in items {
            let manager = match self.eval(&item.context_expr) {
                Ok(item) => item,
                Err(flow) => {
                    result = Err(flow);
                    break;
                }
            };
            self.roots.push(manager);
            managers.push(manager);
            let awaitable = methods::call(
                manager,
                b"__aenter__".as_ptr(),
                "__aenter__".len(),
                0,
                std::ptr::null(),
            );
            if exc::pending() {
                result = Err(Flow::Raise);
                break;
            }
            self.roots.push(awaitable);
            let entered = fiber::await_value(awaitable);
            if exc::pending() {
                result = Err(Flow::Raise);
                break;
            }
            self.roots.push(entered);
            if let Some(target) = &item.optional_vars {
                if let Err(flow) = self.assign(target, entered) {
                    result = Err(flow);
                    break;
                }
            }
        }
        if result.is_ok() {
            result = self.exec_stmts(body);
        }
        let mut exception = None;
        if matches!(result, Err(Flow::Raise)) {
            let item = abi::hydro_exc_value();
            self.roots.push(item);
            abi::hydro_exc_clear();
            exception = Some(item);
        }
        let mut suppressed = false;
        let mut exit_raised = false;
        for manager in managers.iter().rev() {
            let (type_value, value_value) = match exception {
                Some(item) => (value::type_class(item), item),
                None => (value::NONE, value::NONE),
            };
            let mut args = [type_value, value_value, value::NONE];
            let awaitable = methods::call(
                *manager,
                b"__aexit__".as_ptr(),
                "__aexit__".len(),
                3,
                args.as_mut_ptr(),
            );
            if exc::pending() {
                exit_raised = true;
                break;
            }
            self.roots.push(awaitable);
            let outcome = fiber::await_value(awaitable);
            if exc::pending() {
                exit_raised = true;
                break;
            }
            if exception.is_some() && value::truthy(outcome) {
                suppressed = true;
            }
        }
        if exit_raised {
            return Err(Flow::Raise);
        }
        if exception.is_some() {
            if suppressed {
                return Ok(());
            }
            let item = exception.unwrap_or(value::NONE);
            abi::hydro_raise_value(item);
            return Err(Flow::Raise);
        }
        result
    }

    fn delete_target(&mut self, target: &ast::Expr) -> ExecResult {
        match target {
            ast::Expr::Name(name) => {
                let key = value::str_alloc(name.id.to_string());
                self.roots.push(key);
                let _ = methods::call(
                    self.locals,
                    b"__delitem__".as_ptr(),
                    "__delitem__".len(),
                    1,
                    &key,
                );
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(())
            }
            ast::Expr::Attribute(attribute) => {
                let object = self.eval(&attribute.value)?;
                self.roots.push(object);
                let _ = methods::delete_attr(object, attribute.attr.as_ptr(), attribute.attr.len());
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(())
            }
            ast::Expr::Subscript(subscript) => {
                let object = self.eval(&subscript.value)?;
                self.roots.push(object);
                let index = self.subscript_index(object, &subscript.slice)?;
                let _ = container::delete_subscript(object, index);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(())
            }
            _ => Err(raise_tag(
                ExcKind::NotImplementedError,
                "del of this target",
            )),
        }
    }

    fn import_module(&mut self, name: &str) -> EvalResult {
        let name_value = value::str_alloc(name.to_string());
        self.roots.push(name_value);
        self.roots.push(self.globals);
        self.roots.push(self.locals);
        self.roots.push(value::NONE);
        let level = ops::int_result(0);
        let args = [name_value, self.globals, self.locals, value::NONE, level];
        let module = modules::builtins::import_from_core(&args);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        Ok(module)
    }

    fn exec_import_from(&mut self, node: &ast::StmtImportFrom) -> ExecResult {
        // `ImportFrom.level` is the numeric count of leading dots; zero is an
        // absolute import and must not be mistaken for a relative one.
        let level = node.level.as_ref().map(|level| level.to_u32()).unwrap_or(0) as i64;
        // `from . import x` carries no module name; the runtime importer
        // resolves the empty spelling against the caller's `__package__`.
        let module_name: String = match &node.module {
            Some(name) => name.to_string(),
            None if level > 0 => String::new(),
            None => {
                return Err(raise_tag(
                    ExcKind::SyntaxError,
                    "relative import with no known parent package",
                ))
            }
        };
        let mut from_items = Vec::with_capacity(node.names.len());
        for alias in &node.names {
            let item = value::str_alloc(alias.name.to_string());
            self.roots.push(item);
            from_items.push(item);
        }
        let fromlist = value::tuple_new(from_items);
        self.roots.push(fromlist);
        let name_value = value::str_alloc(module_name.to_string());
        self.roots.push(name_value);
        let level_value = ops::int_result(level);
        let args = [name_value, self.globals, self.locals, fromlist, level_value];
        let module = modules::builtins::import_from_core(&args);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        self.roots.push(module);
        // The absolute name of a relative import is resolved inside the
        // runtime importer, so the source spelling (`foo` at level 1) would
        // build the wrong dotted submodule path and the wrong `cannot import
        // name` message. An absolute import keeps its spelling, exactly like
        // `_handle_fromlist`'s use of the name it passed to `__import__`.
        let resolved_name = if level == 0 {
            module_name.to_string()
        } else {
            modules::importlib_machinery::module_name(module)
                .unwrap_or_else(|| module_name.to_string())
        };
        for alias in &node.names {
            if alias.name.as_str() == "*" {
                // Importlib represents user modules as namespace pairs; native
                // and registered modules expose a dict-backed `module_dict`.
                let entries: Vec<(String, i64)> = if let Some(pairs) = value::as_namespace(module) {
                    pairs.to_vec()
                } else {
                    let namespace = crate::modules::module_dict(&resolved_name);
                    self.roots.push(namespace);
                    value::as_dict(namespace)
                        .map(|pairs| {
                            pairs
                                .iter()
                                .filter_map(|(name, value)| {
                                    value::as_str(*name).map(|name| (name.to_string(), *value))
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let all = entries
                    .iter()
                    .find(|(name, _)| name == "__all__")
                    .map(|(_, value)| *value);
                let names: Vec<String> = if let Some(items) =
                    all.and_then(|set| value::as_list(set).or_else(|| value::as_tuple(set)))
                {
                    items
                        .iter()
                        .filter_map(|item| value::as_str(*item).map(str::to_string))
                        .collect()
                } else {
                    entries
                        .iter()
                        .map(|(name, _)| name.clone())
                        .filter(|name| !name.starts_with('_'))
                        .collect()
                };
                let mut bindings = Vec::with_capacity(names.len());
                for name in names {
                    let member = entries
                        .iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| *value)
                        .unwrap_or_else(|| methods::getattr(module, name.as_ptr(), name.len()));
                    if exc::pending() {
                        return Err(Flow::Raise);
                    }
                    bindings.push((name, member));
                }
                for (name, member) in bindings {
                    self.bind(&name, member);
                }
                continue;
            }
            let mut member = methods::getattr(module, alias.name.as_ptr(), alias.name.len());
            if exc::pending() {
                if exc::pending_tag() != i64::from(ExcKind::AttributeError.tag()) {
                    return Err(Flow::Raise);
                }
                exc::clear();
                // CPython's `from <module> import <name>` only tries the
                // dotted submodule when the object is a package
                // (`hasattr(module, '__path__')`). A plain module that lacks
                // the attribute is a failed from-import (`ImportError: cannot
                // import name ...`), never a missing dotted module.
                let is_package = modules::importlib_util::module_is_package(module);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                if !is_package {
                    runtime_builtins::cannot_import_name(alias.name.as_str(), &resolved_name);
                    return Err(Flow::Raise);
                }
                // `from package import submodule` imports the submodule when
                // the package itself has no such attribute. Static imports of
                // `test.support` compile its submodules into the program, so
                // the call below normally returns the registered module.
                let dotted = value::str_alloc(format!("{resolved_name}.{}", alias.name));
                self.roots.push(dotted);
                let imported = modules::importlib::call("import_module", &[dotted]);
                if exc::pending() {
                    // `_handle_fromlist` reports a genuinely absent submodule
                    // as `ImportError: cannot import name ...`, but propagates
                    // a failure raised while importing it (a different missing
                    // module keeps its own `ModuleNotFoundError`).
                    if exc::pending_tag() == i64::from(ExcKind::ModuleNotFoundError.tag())
                        && missing_module_name(exc::pending_value()).as_deref()
                            == value::as_str(dotted)
                    {
                        exc::clear();
                        runtime_builtins::cannot_import_name(alias.name.as_str(), &resolved_name);
                    }
                    return Err(Flow::Raise);
                }
                self.roots.push(imported);
                member = imported;
            }
            let binding = alias
                .asname
                .as_deref()
                .unwrap_or_else(|| alias.name.as_str());
            self.bind(binding, member);
        }
        Ok(())
    }

    fn exec_class(&mut self, node: &ast::StmtClassDef) -> ExecResult {
        let name = node.name.to_string();
        let name_value = value::str_alloc(name.clone());
        self.roots.push(name_value);
        let qualname_value = value::str_alloc(name.clone());
        self.roots.push(qualname_value);
        let module_value = value::str_alloc(module_label(self.globals));
        self.roots.push(module_value);
        let key_name = value::str_alloc("__name__".to_string());
        self.roots.push(key_name);
        let key_qualname = value::str_alloc("__qualname__".to_string());
        self.roots.push(key_qualname);
        let key_module = value::str_alloc("__module__".to_string());
        self.roots.push(key_module);
        let namespace = value::dict_new(vec![
            (key_name, name_value),
            (key_qualname, qualname_value),
            (key_module, module_value),
        ]);
        self.roots.push(namespace);

        // Class-body cells: `__classdict__` is the namespace being built and
        // is readable from nested scopes immediately; `__class__` is filled in
        // once `__build_class__` returns. Neither is a namespace entry, so the
        // body itself cannot read them before they are bound, matching CPython.
        let key_classdict = value::str_alloc("__classdict__".to_string());
        self.roots.push(key_classdict);
        let cells = value::dict_new(vec![(key_classdict, namespace)]);
        self.roots.push(cells);

        // The class namespace is not a closure: pass the enclosing scopes and
        // the cells, not this namespace, to nested scopes.
        let envs = self.environment();
        {
            let mut body = Interp::new(
                self.globals,
                namespace,
                None,
                (envs, Some(cells)),
                self.filename.clone(),
                false,
                self.templates.clone(),
            );
            body.scope = InterpScope::Class;
            body.source = self.source.clone();
            body.frame_name = self.frame_name.clone();
            body.exec_stmts(&node.body)?;
        }

        let mut base_values = Vec::with_capacity(node.bases.len());
        for base in &node.bases {
            let item = self.eval(base)?;
            self.roots.push(item);
            base_values.push(item);
        }
        let bases = value::tuple_new(base_values);
        self.roots.push(bases);

        // `metaclass=` is `__build_class__`'s parameter, not a class-header
        // keyword: it selects the metaclass and is never forwarded to the
        // metaclass hooks or `__init_subclass__`. A `**mapping` operand binds
        // the same parameter, exactly like CPython's call convention.
        let mut keywords: Vec<(String, i64)> = Vec::with_capacity(node.keywords.len());
        let mut metaclass = None;
        for keyword in &node.keywords {
            let item = self.eval(&keyword.value)?;
            self.roots.push(item);
            match &keyword.arg {
                Some(argument) => {
                    if argument == "metaclass" {
                        if metaclass.replace(item).is_some() {
                            return Err(type_error(
                                "__build_class__() got multiple values for keyword \
                                 argument 'metaclass'",
                            ));
                        }
                    } else {
                        keywords.push((argument.to_string(), item));
                    }
                }
                None => {
                    let Some(entries) = value::as_dict(item) else {
                        return Err(type_error("class keywords ** operand must be a mapping"));
                    };
                    let entries = entries.to_vec();
                    for (key, item) in entries {
                        let Some(argument) = value::as_str(key) else {
                            return Err(type_error("keywords must be strings"));
                        };
                        if argument == "metaclass" {
                            if metaclass.replace(item).is_some() {
                                return Err(type_error(
                                    "__build_class__() got multiple values for keyword \
                                     argument 'metaclass'",
                                ));
                            }
                        } else {
                            self.roots.push(item);
                            keywords.push((argument.to_string(), item));
                        }
                    }
                }
            }
        }

        // A class statement is `__build_class__`: the selected metaclass runs
        // `__prepare__` (the mapping it returns collects the body's entries)
        // and then its `__new__`/`__init__`, while `__init_subclass__` receives
        // the header keywords. The step is unconditional — a class with no
        // explicit `metaclass=` and no keywords can still inherit one from a
        // base (`class Color(Enum)` inherits `EnumType`), whose protocol must
        // run exactly as it does for the statically compiled statement. The
        // allocator-only `type_new` entry point is `type.__new__` itself and
        // deliberately skips those hooks; it is not class-statement creation.
        let mut class = runtime_builtins::type_build_class_keywords(
            metaclass.unwrap_or(value::NONE),
            name_value,
            bases,
            namespace,
            &keywords,
        );
        if exc::pending() {
            return Err(Flow::Raise);
        }
        self.roots.push(class);
        // The class now exists: fill the `__class__` cell that methods and
        // nested functions defined in the body captured by reference.
        let _ = dict_set_str(cells, &mut self.roots, "__class__", class);
        // A class body's leading string literal becomes the class `__doc__`.
        if let Some(docstring) = node.body.first().and_then(|stmt| match stmt {
            ast::Stmt::Expr(expr) => match expr.value.as_ref() {
                ast::Expr::Constant(constant) => match &constant.value {
                    ast::Constant::Str(text) => Some(text.to_string()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }) {
            let text = value::str_alloc(docstring);
            self.roots.push(text);
            value::class_set_attr(class, "__doc__".to_string(), text);
        }
        for decorator in node.decorator_list.iter().rev() {
            let function = self.eval(decorator)?;
            self.roots.push(function);
            class = self.call_value(function, vec![class], Vec::new())?;
        }
        self.bind(&name, class);
        Ok(())
    }

    // -- functions --------------------------------------------------------

    fn make_function(
        &mut self,
        def: DynDef,
        name: String,
        args: &ast::Arguments,
        decorators: &[ast::Expr],
        is_async: bool,
    ) -> EvalResult {
        let envs = self.environment();
        let hidden = 2 + envs.len();
        // A `def`/`lambda` whose own scope contains a `yield` is a generator
        // function: calling it must produce a suspended fiber instead of
        // running the body. The runtime binder already does that for a wrapper
        // carrying `FUNCTION_FLAG_GENERATOR`, so the flag is the only hook the
        // evaluator needs here.
        let generator = match &def {
            DynDef::Function { body, .. } => body_has_yield(body),
            DynDef::Lambda { body, .. } => expr_has_yield(body),
            DynDef::GenExp { .. } => true,
        };
        // PEP 257: the first statement of a `def` body, when it is a string
        // literal, becomes the function's `__doc__`. A `lambda` never has one.
        let docstring = match &def {
            DynDef::Function { body, .. } => body.first().and_then(|stmt| match stmt {
                ast::Stmt::Expr(expr) => match expr.value.as_ref() {
                    ast::Expr::Constant(constant) => match &constant.value {
                        ast::Constant::Str(text) => Some(text.to_string()),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            }),
            DynDef::Lambda { .. } | DynDef::GenExp { .. } => None,
        };

        let mut plans: Vec<(String, ParamKind, Option<ast::Expr>)> = Vec::new();
        for argument in &args.posonlyargs {
            plans.push((
                argument.def.arg.to_string(),
                ParamKind::PosOnly,
                argument.default.as_ref().map(|default| (**default).clone()),
            ));
        }
        for argument in &args.args {
            plans.push((
                argument.def.arg.to_string(),
                ParamKind::Positional,
                argument.default.as_ref().map(|default| (**default).clone()),
            ));
        }
        if let Some(vararg) = &args.vararg {
            plans.push((vararg.arg.to_string(), ParamKind::VarArg, None));
        }
        for argument in &args.kwonlyargs {
            plans.push((
                argument.def.arg.to_string(),
                ParamKind::KwOnly,
                argument.default.as_ref().map(|default| (**default).clone()),
            ));
        }
        if let Some(kwarg) = &args.kwarg {
            plans.push((kwarg.arg.to_string(), ParamKind::KwArg, None));
        }

        let slot_names: Vec<String> = plans.iter().map(|(name, _, _)| name.clone()).collect();
        let id = register_def(
            def,
            name.clone(),
            self.filename.clone(),
            self.source.clone(),
            self.templates.clone(),
            slot_names,
            hidden,
        );

        let mut signature: Vec<value::ParamMeta> = Vec::with_capacity(hidden + plans.len());
        signature.push(value::ParamMeta {
            name: HIDDEN_ID.to_string(),
            kind: ParamKind::KwOnly,
            default: Some(int_value(id as i64)),
        });
        signature.push(value::ParamMeta {
            name: HIDDEN_GLOBALS.to_string(),
            kind: ParamKind::KwOnly,
            default: Some(self.globals),
        });
        for (index, env) in envs.iter().enumerate() {
            signature.push(value::ParamMeta {
                name: format!("{HIDDEN_ENV}{index}"),
                kind: ParamKind::KwOnly,
                default: Some(*env),
            });
        }
        let mut visible_names: Vec<String> = Vec::new();
        for (param_name, kind, default) in &plans {
            let default_value = match default {
                Some(expression) => {
                    let item = self.eval(expression)?;
                    self.roots.push(item);
                    Some(item)
                }
                None => None,
            };
            if matches!(kind, &ParamKind::PosOnly | &ParamKind::Positional) {
                visible_names.push(param_name.clone());
            }
            signature.push(value::ParamMeta {
                name: param_name.clone(),
                kind: *kind,
                default: default_value,
            });
        }

        let arity = args.posonlyargs.len() + args.args.len();
        let mut flags = value::FUNCTION_FLAG_VARARGS | value::FUNCTION_FLAG_DYNAMIC_DEFAULTS;
        if generator {
            flags |= value::FUNCTION_FLAG_GENERATOR;
        }
        if is_async {
            flags |= value::FUNCTION_FLAG_ASYNC;
        }
        let function = value::function_new_with_flags(0, arity, name, flags);
        self.roots.push(function);
        // CPython stamps a freshly defined function with
        // `globals()['__name__']`; mirror the rule the evaluator already uses
        // for dynamic class bodies so `f.__module__` names the defining module
        // instead of being synthesized later by the attribute fallback.
        let module = value::str_alloc(module_label(self.globals));
        self.roots.push(module);
        value::function_set_module(function, module);
        value::function_set_full_entry(function, dyn_full_entry as *const () as usize);
        value::function_set_signature(function, signature);
        value::function_set_params(function, visible_names);
        if let Some(docstring) = docstring {
            let text = value::str_alloc(docstring);
            self.roots.push(text);
            let _ = value::function_setattr(function, "__doc__", text);
        }
        let mut function = function;
        for decorator in decorators.iter().rev() {
            let callable = self.eval(decorator)?;
            self.roots.push(callable);
            function = self.call_value(callable, vec![function], Vec::new())?;
        }
        Ok(function)
    }

    /// Whether `function` is the `super` builtin (bare or `builtins`-qualified).
    fn is_super_function(function: i64) -> bool {
        let Some(function) = value::as_function(function) else {
            return false;
        };
        matches!(
            &function.body,
            value::FunctionBody::Builtin(Builtin::Super)
                | value::FunctionBody::Native {
                    module: "builtins",
                    name: "super",
                }
        )
    }

    fn call_value(
        &mut self,
        function: i64,
        args: Vec<i64>,
        keywords: Vec<(String, i64)>,
    ) -> EvalResult {
        self.roots.push(function);
        for item in &args {
            self.roots.push(*item);
        }
        let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
        for (name, item) in &keywords {
            let key = value::str_alloc(name.clone());
            self.roots.push(key);
            self.roots.push(*item);
            pairs.push(key);
            pairs.push(*item);
        }
        let result = if pairs.is_empty() {
            runtime_builtins::call(function, args.len(), args.as_ptr())
        } else {
            runtime_builtins::call_kw(
                function,
                args.len(),
                args.as_ptr(),
                keywords.len(),
                pairs.as_ptr(),
            )
        };
        if exc::pending() {
            return Err(Flow::Raise);
        }
        Ok(result)
    }

    // -- expressions ------------------------------------------------------

    fn eval(&mut self, expression: &ast::Expr) -> EvalResult {
        match expression {
            ast::Expr::Constant(constant) => Ok(self.constant(&constant.value)),
            ast::Expr::Name(name) => {
                if let Some(range) =
                    rustpython_parser::template::template_placeholder_range(name.id.as_str())
                {
                    if let Some(template) = self
                        .templates
                        .iter()
                        .find(|template| template.range == range)
                        .cloned()
                    {
                        return self.eval_template(&template);
                    }
                }
                match self.lookup(&name.id) {
                    Some(item) => Ok(item),
                    None => Err(raise_tag(
                        ExcKind::NameError,
                        &format!("name '{}' is not defined", name.id),
                    )),
                }
            }
            ast::Expr::Attribute(attribute) => {
                let object = self.eval(&attribute.value)?;
                self.roots.push(object);
                let item = methods::getattr(object, attribute.attr.as_ptr(), attribute.attr.len());
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(item)
            }
            ast::Expr::Subscript(subscript) => {
                let object = self.eval(&subscript.value)?;
                self.roots.push(object);
                self.subscript(object, &subscript.slice)
            }
            ast::Expr::BinOp(binary) => {
                let left = self.eval(&binary.left)?;
                self.roots.push(left);
                let right = self.eval(&binary.right)?;
                self.roots.push(right);
                let result = ops::binop(binop_code(binary.op), left, right);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(result)
            }
            ast::Expr::UnaryOp(unary) => {
                let operand = self.eval(&unary.operand)?;
                self.roots.push(operand);
                let result = ops::unop(unop_code(unary.op), operand);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(result)
            }
            ast::Expr::BoolOp(boolean) => {
                let deciding_and = matches!(boolean.op, ast::BoolOp::And);
                let mut last = value::NONE;
                for expression in &boolean.values {
                    let item = self.eval(expression)?;
                    self.roots.push(item);
                    let truth = value::truthy(item);
                    last = item;
                    if deciding_and != truth {
                        break;
                    }
                }
                Ok(last)
            }
            ast::Expr::Compare(compare) => self.eval_compare(compare),
            ast::Expr::Call(call) => self.eval_call(call),
            ast::Expr::List(list) => {
                let items = self.eval_elements(&list.elts)?;
                let result = value::list_new(items);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(result)
            }
            ast::Expr::Tuple(tuple) => {
                let items = self.eval_elements(&tuple.elts)?;
                Ok(value::tuple_new(items))
            }
            ast::Expr::Set(set) => {
                let items = self.eval_elements(&set.elts)?;
                let result = value::set_new(items);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(result)
            }
            ast::Expr::Dict(dict) => self.eval_dict(dict),
            ast::Expr::IfExp(conditional) => {
                let test = self.eval(&conditional.test)?;
                if value::truthy(test) {
                    self.eval(&conditional.body)
                } else {
                    self.eval(&conditional.orelse)
                }
            }
            ast::Expr::NamedExpr(named) => {
                let item = self.eval(&named.value)?;
                self.roots.push(item);
                // PEP 572: an assignment expression inside a comprehension
                // binds in the nearest enclosing non-comprehension scope, so
                // it is not a local of the comprehension frame.
                if self.scope == InterpScope::Comprehension {
                    if let ast::Expr::Name(name) = &*named.target {
                        let _ = dict_set_str(self.walrus, &mut self.roots, &name.id, item);
                    } else {
                        self.assign(&named.target, item)?;
                    }
                } else {
                    self.assign(&named.target, item)?;
                }
                Ok(item)
            }
            ast::Expr::Lambda(lambda) => self.make_function(
                DynDef::Lambda {
                    args: (*lambda.args).clone(),
                    body: lambda.body.clone(),
                },
                "<lambda>".to_string(),
                &lambda.args,
                &[],
                false,
            ),
            ast::Expr::JoinedStr(joined) => self.eval_joined_str(&joined.values),
            ast::Expr::FormattedValue(_) => Err(raise_tag(
                ExcKind::NotImplementedError,
                "a bare formatted-value expression",
            )),
            ast::Expr::Starred(starred) => self.eval(&starred.value),
            ast::Expr::ListComp(comprehension) => self.eval_comprehension(
                &comprehension.generators,
                CompKind::List((*comprehension.elt).clone()),
            ),
            ast::Expr::SetComp(comprehension) => self.eval_comprehension(
                &comprehension.generators,
                CompKind::Set((*comprehension.elt).clone()),
            ),
            ast::Expr::DictComp(comprehension) => self.eval_comprehension(
                &comprehension.generators,
                CompKind::Dict((*comprehension.key).clone(), (*comprehension.value).clone()),
            ),
            // A generator expression is a real lazy generator: the outermost
            // iterable is evaluated (and checked for iterability) at creation,
            // the rest of the comprehension runs on a fiber only when the
            // consumer asks for the next item.
            ast::Expr::GeneratorExp(comprehension) => {
                if comprehension
                    .generators
                    .iter()
                    .any(|generator| generator.is_async)
                {
                    // Asynchronous generator expressions keep the eager
                    // materialising path: the evaluator has no async-generator
                    // fiber support.
                    let list = self.eval_comprehension(
                        &comprehension.generators,
                        CompKind::List((*comprehension.elt).clone()),
                    )?;
                    Ok(iter::iter_new(list))
                } else {
                    self.make_genexp(comprehension)
                }
            }
            ast::Expr::Await(node) => {
                // `await` shares the runtime's one await driver: inside a
                // coroutine fiber it suspends outward as the awaited object
                // requires; at the top level (PyCF_ALLOW_TOP_LEVEL_AWAIT) it
                // services the suspension synchronously.
                let awaited = self.eval(&node.value)?;
                self.roots.push(awaited);
                let result = fiber::await_value(awaited);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(result);
                Ok(result)
            }
            ast::Expr::Yield(node) => {
                // `yield`/`yield value` lowers to the fiber suspension point
                // used by generated code. The produced value is rooted while
                // the fiber is suspended (the evaluation frame's shadow stack
                // follows the fiber switch), and the resume value - `None` for
                // `next()`, the `send()` argument, or the exception injected
                // by `throw()`/`close()` - continues the expression.
                let yielded = match &node.value {
                    Some(expression) => self.eval(expression)?,
                    None => value::NONE,
                };
                self.roots.push(yielded);
                let sent = fiber::yield_value(yielded);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(sent);
                Ok(sent)
            }
            ast::Expr::YieldFrom(node) => {
                // Delegation (`send`/`throw`/`close` forwarding and the
                // delegate's return value) is implemented once, for both
                // generated and interpreted generators, by the fiber runtime.
                let delegate = self.eval(&node.value)?;
                self.roots.push(delegate);
                let result = fiber::yield_from_value(delegate);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                self.roots.push(result);
                Ok(result)
            }
            ast::Expr::Slice(_) => Err(raise_syntax("a slice is only valid inside a subscript")),
        }
    }

    /// Builds a PEP 750 `string.templatelib.Template` for one literal group.
    fn eval_template(&mut self, template: &TemplateString) -> EvalResult {
        let mut strings: Vec<i64> = Vec::with_capacity(template.strings.len());
        for part in &template.strings {
            let text = value::str_alloc(part.value.clone());
            self.roots.push(text);
            strings.push(text);
        }
        let mut interpolations: Vec<i64> = Vec::with_capacity(template.interpolations.len());
        for interpolation in &template.interpolations {
            let value = self.eval(&interpolation.value)?;
            self.roots.push(value);
            let format_spec = match &interpolation.format_spec {
                Some(spec) => {
                    let spec = self.eval(spec)?;
                    self.roots.push(spec);
                    spec
                }
                None => value::NONE,
            };
            let conversion = match interpolation.conversion {
                ast::ConversionFlag::None => 0,
                ast::ConversionFlag::Str => 1,
                ast::ConversionFlag::Repr => 2,
                ast::ConversionFlag::Ascii => 3,
            };
            let expression = interpolation.expression.as_bytes();
            let item = abi::hydro_interpolation_new(
                value,
                expression.as_ptr(),
                expression.len(),
                conversion,
                format_spec,
                u8::from(interpolation.self_documenting),
            );
            if exc::pending() {
                return Err(Flow::Raise);
            }
            self.roots.push(item);
            interpolations.push(item);
        }
        let strings_token = abi::hydro_gc_scope_push(strings.as_ptr(), strings.len());
        let interpolations_token =
            abi::hydro_gc_scope_push(interpolations.as_ptr(), interpolations.len());
        let result = abi::hydro_template_new(
            strings.len(),
            strings.as_ptr(),
            interpolations.len(),
            interpolations.as_ptr(),
        );
        abi::hydro_gc_scope_pop(interpolations_token);
        abi::hydro_gc_scope_pop(strings_token);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        Ok(result)
    }

    fn constant(&mut self, constant: &ast::Constant) -> i64 {
        match constant {
            ast::Constant::None => value::NONE,
            ast::Constant::Bool(boolean) => value::bool_value(*boolean),
            ast::Constant::Str(text) => value::str_alloc(text.clone()),
            ast::Constant::Bytes(bytes) => value::bytes_new(bytes.clone()),
            ast::Constant::Int(integer) => integer_literal(&integer.to_string()),
            ast::Constant::Float(float) => value::float_new(*float),
            ast::Constant::Complex { real, imag } => runtime_builtins::build_complex(*real, *imag),
            ast::Constant::Tuple(items) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    let item = self.constant(item);
                    self.roots.push(item);
                    values.push(item);
                }
                value::tuple_new(values)
            }
            ast::Constant::Ellipsis => modules::module_get_by_name("builtins", "Ellipsis"),
        }
    }

    fn eval_compare(&mut self, compare: &ast::ExprCompare) -> EvalResult {
        let mut left = self.eval(&compare.left)?;
        self.roots.push(left);
        for (operator, expression) in compare.ops.iter().zip(&compare.comparators) {
            let right = self.eval(expression)?;
            self.roots.push(right);
            let result = ops::binop(compare_code(*operator), left, right);
            if exc::pending() {
                return Err(Flow::Raise);
            }
            self.roots.push(result);
            if !value::truthy(result) {
                return Ok(result);
            }
            left = right;
        }
        Ok(value::TRUE)
    }

    fn eval_call(&mut self, call: &ast::ExprCall) -> EvalResult {
        let function = self.eval(&call.func)?;
        self.roots.push(function);
        // The static frontend materialises `locals()`/`dir()`/`vars()` from
        // live slots and appends the owning module name to `globals()`. The
        // runtime compiler has no codegen pass, but the activation already
        // holds both namespace mappings: serve a direct call from them instead
        // of letting the builtin take its "first-class value has no frame
        // context" path. Name lookup through the `builtins` module yields a
        // `Native` wrapper rather than the canonical `Builtin` value, so both
        // spellings are recognised; a rebound name holds some other value and
        // is called normally.
        if call.args.is_empty() && call.keywords.is_empty() {
            if let Some(builtin) = builtin_of_callable(function) {
                if matches!(
                    builtin,
                    Builtin::Globals | Builtin::Locals | Builtin::Dir | Builtin::Vars
                ) {
                    return self.namespace_builtin(builtin);
                }
            }
        }
        let mut args: Vec<i64> = Vec::with_capacity(call.args.len());
        for argument in &call.args {
            match argument {
                ast::Expr::Starred(starred) => {
                    let item = self.eval(&starred.value)?;
                    self.roots.push(item);
                    args.extend(self.iterate(item)?);
                }
                other => {
                    let item = self.eval(other)?;
                    self.roots.push(item);
                    args.push(item);
                }
            }
        }
        let mut keywords: Vec<(String, i64)> = Vec::with_capacity(call.keywords.len());
        for keyword in &call.keywords {
            let item = self.eval(&keyword.value)?;
            self.roots.push(item);
            match &keyword.arg {
                Some(argument) => keywords.push((argument.to_string(), item)),
                None => {
                    let Some(entries) = value::mapping_pairs(item) else {
                        return Err(type_error("argument after ** must be a mapping"));
                    };
                    let entries = entries.to_vec();
                    for (key, item) in entries {
                        let Some(argument) = value::as_str(key) else {
                            return Err(type_error("keywords must be strings"));
                        };
                        if keywords.iter().any(|(existing, _)| existing == argument) {
                            return Err(type_error(&format!(
                                "got multiple values for keyword argument '{argument}'"
                            )));
                        }
                        self.roots.push(item);
                        keywords.push((argument.to_string(), item));
                    }
                }
            }
        }
        // A missing (or explicit `None`) globals argument means the call
        // inherits the caller's frame namespaces, which the evaluator must
        // supply itself because no generated activation describes it.
        if keywords.is_empty()
            && !args.is_empty()
            && args.get(1).is_none_or(|item| *item == value::NONE)
        {
            match builtin_of_callable(function) {
                Some(Builtin::Eval) => return self.call_nested_eval(&args),
                Some(Builtin::Exec) => return self.call_nested_exec(&args),
                _ => {}
            }
        }
        if args.is_empty()
            && keywords.is_empty()
            && self.receiver != value::NONE
            && methods::defining_class() != value::NONE
            && Self::is_super_function(function)
        {
            let proxy = methods::super_proxy(self.receiver, 0, std::ptr::null());
            if exc::pending() {
                return Err(Flow::Raise);
            }
            return Ok(proxy);
        }
        self.call_value(function, args, keywords)
    }

    /// `globals()`, `locals()`, `dir()` and `vars()` without arguments, served
    /// from the activation's namespace mappings.
    ///
    /// `globals()` must return the mapping `eval`/`exec` received (or the
    /// module's live view), not a fresh dict: callers read and write it through
    /// the returned object. `locals()`/`vars()` follow CPython's frame rule: a
    /// module or class body exposes its live namespace, while a function or
    /// comprehension frame hands out a snapshot of its locals (so a list
    /// comprehension's iteration variable is visible there). `dir()` is the
    /// sorted key list of the same mapping.
    fn namespace_builtin(&mut self, builtin: Builtin) -> EvalResult {
        let locals = if self.has_live_locals() {
            self.locals
        } else {
            snapshot_dict(self.locals)
        };
        match builtin {
            Builtin::Globals => Ok(self.globals),
            Builtin::Locals | Builtin::Vars => Ok(locals),
            Builtin::Dir => {
                self.roots.push(locals);
                let mut names: Vec<String> = value::as_dict(locals)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|(key, _)| value::as_str(*key).map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                names.sort_unstable();
                let items = names.into_iter().map(value::str_alloc).collect();
                Ok(value::list_new(items))
            }
            _ => unreachable!("not a namespace builtin"),
        }
    }

    /// A nested `eval(source)` / `exec(source)` call with no explicit
    /// namespaces sees this activation's globals and locals (CPython's frame
    /// rule), not whichever generated activation happens to be running.
    fn call_nested_eval(&mut self, args: &[i64]) -> EvalResult {
        let (globals, locals, mirror) = self.nested_namespaces();
        self.roots.push(globals);
        self.roots.push(locals);
        let scope = CallerScope {
            globals,
            locals,
            mirror,
        };
        let result = eval_impl(args, Some(&scope));
        if exc::pending() {
            Err(Flow::Raise)
        } else {
            Ok(result)
        }
    }

    fn call_nested_exec(&mut self, args: &[i64]) -> EvalResult {
        let (globals, locals, mirror) = self.nested_namespaces();
        self.roots.push(globals);
        self.roots.push(locals);
        let scope = CallerScope {
            globals,
            locals,
            mirror,
        };
        let _ = exec_impl(args, Some(&scope));
        if exc::pending() {
            Err(Flow::Raise)
        } else {
            Ok(value::NONE)
        }
    }

    /// `match subject:` over the pattern forms the runtime evaluator supports:
    /// literals/singletons, sequences (with `*rest`), mappings (`**rest`),
    /// classes (positional via `__match_args__` and keyword attributes), `|`,
    /// captures and wildcards, with guards.
    fn exec_match(&mut self, node: &ast::StmtMatch) -> Result<(), Flow> {
        let subject = self.eval(&node.subject)?;
        self.roots.push(subject);
        for case in &node.cases {
            let mark = self.roots.mark();
            let mut bound_names = Vec::new();
            Self::collect_pattern_bindings(&case.pattern, &mut bound_names);
            let mut previous = Vec::with_capacity(bound_names.len());
            for name in &bound_names {
                let old = dict_lookup(self.locals, name);
                if let Some(item) = old {
                    self.roots.push(item);
                }
                previous.push(old);
            }
            let matched = match self.pattern_matches(&case.pattern, subject) {
                Ok(matched) => matched,
                Err(flow) => {
                    self.restore_pattern_bindings(&bound_names, &previous);
                    self.roots.truncate(mark);
                    return Err(flow);
                }
            };
            if !matched {
                self.restore_pattern_bindings(&bound_names, &previous);
                self.roots.truncate(mark);
                continue;
            }
            if let Some(guard) = &case.guard {
                let result = self.eval(guard)?;
                self.roots.push(result);
                let truth = value::truthy(result);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                if !truth {
                    self.roots.truncate(mark);
                    continue;
                }
            }
            let result = self.exec_stmts(&case.body);
            self.roots.truncate(mark);
            return result;
        }
        Ok(())
    }

    /// Names a pattern binds when it matches, in binding order and without
    /// duplicates.
    fn collect_pattern_bindings(pattern: &ast::Pattern, out: &mut Vec<String>) {
        let push = |out: &mut Vec<String>, name: &str| {
            if !out.iter().any(|existing| existing == name) {
                out.push(name.to_string());
            }
        };
        match pattern {
            ast::Pattern::MatchAs(capture) => {
                if let Some(inner) = &capture.pattern {
                    Self::collect_pattern_bindings(inner, out);
                }
                if let Some(name) = &capture.name {
                    push(out, name.as_str());
                }
            }
            ast::Pattern::MatchOr(or_pattern) => {
                for alternative in &or_pattern.patterns {
                    Self::collect_pattern_bindings(alternative, out);
                }
            }
            ast::Pattern::MatchSequence(sequence) => {
                for child in &sequence.patterns {
                    Self::collect_pattern_bindings(child, out);
                }
            }
            ast::Pattern::MatchMapping(mapping) => {
                for child in &mapping.patterns {
                    Self::collect_pattern_bindings(child, out);
                }
                if let Some(rest) = &mapping.rest {
                    push(out, rest.as_str());
                }
            }
            ast::Pattern::MatchClass(class) => {
                for child in &class.patterns {
                    Self::collect_pattern_bindings(child, out);
                }
                for child in &class.kwd_patterns {
                    Self::collect_pattern_bindings(child, out);
                }
            }
            ast::Pattern::MatchStar(star) => {
                if let Some(name) = &star.name {
                    push(out, name.as_str());
                }
            }
            ast::Pattern::MatchValue(_) | ast::Pattern::MatchSingleton(_) => {}
        }
    }

    /// Undoes the local bindings a failed pattern made: restores every
    /// pre-existing local value, or removes a name the pattern introduced.
    /// CPython only commits a pattern's captures once the whole pattern
    /// matches, so a failed case must not leave partial bindings behind.
    fn restore_pattern_bindings(&mut self, names: &[String], previous: &[Option<i64>]) {
        for (name, old) in names.iter().zip(previous.iter()) {
            match old {
                Some(item) => self.set_local(name, *item),
                None => {
                    if dict_lookup(self.locals, name).is_some() {
                        let key = value::str_alloc(name.clone());
                        self.roots.push(key);
                        let _ = container::delete_subscript(self.locals, key);
                    }
                }
            }
        }
    }

    /// Tests `pattern` against `subject`. Roots added while evaluating the
    /// pattern's expressions/attributes are scoped to this call: anything a
    /// capture binds is stored in the locals mapping (with its write barrier),
    /// so the scratch roots can be dropped once the result is known.
    fn pattern_matches(&mut self, pattern: &ast::Pattern, subject: i64) -> Result<bool, Flow> {
        let mark = self.roots.mark();
        let matched = self.match_pattern(pattern, subject);
        self.roots.truncate(mark);
        matched
    }

    fn match_pattern(&mut self, pattern: &ast::Pattern, subject: i64) -> Result<bool, Flow> {
        match pattern {
            ast::Pattern::MatchValue(value) => {
                let expected = self.eval(&value.value)?;
                self.roots.push(expected);
                let equal = container::equals(subject, expected);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(equal)
            }
            ast::Pattern::MatchSingleton(singleton) => Ok(match singleton.value {
                ast::Constant::None => subject == value::NONE,
                ast::Constant::Bool(true) => subject == value::TRUE,
                ast::Constant::Bool(false) => subject == value::FALSE,
                _ => false,
            }),
            ast::Pattern::MatchOr(or) => {
                for alternative in &or.patterns {
                    if self.pattern_matches(alternative, subject)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            ast::Pattern::MatchAs(capture) => {
                if let Some(inner) = &capture.pattern {
                    if !self.pattern_matches(inner, subject)? {
                        return Ok(false);
                    }
                }
                if let Some(name) = &capture.name {
                    self.set_local(name, subject);
                }
                Ok(true)
            }
            ast::Pattern::MatchSequence(sequence) => self.match_sequence_pattern(sequence, subject),
            ast::Pattern::MatchMapping(mapping) => self.match_mapping_pattern(mapping, subject),
            ast::Pattern::MatchClass(class) => self.match_class_pattern(class, subject),
            ast::Pattern::MatchStar(_) => Err(raise_tag(
                ExcKind::NotImplementedError,
                "star pattern outside a sequence",
            )),
        }
    }

    /// Whether `subject` is a sequence for a sequence pattern. Native
    /// lists/tuples/strings/bytes (and their subclasses), ranges, views and
    /// user classes providing `__getitem__` all qualify; mappings do not.
    fn is_sequence_pattern_subject(subject: i64) -> bool {
        if value::as_list(subject).is_some()
            || value::as_tuple(subject).is_some()
            || value::as_str(subject).is_some()
            || value::as_bytes(subject).is_some()
            || value::as_memoryview(subject).is_some()
            || value::range_bounds(subject).is_some()
        {
            return true;
        }
        value::as_instance(subject).is_some_and(|state| {
            !value::is_native_dict_subclass(state.class)
                && value::class_lookup(state.class, "__getitem__").is_some()
        })
    }

    fn sequence_item(&mut self, subject: i64, position: i64) -> Result<i64, Flow> {
        let item = container::subscript(subject, ops::int_result(position));
        if exc::pending() {
            return Err(Flow::Raise);
        }
        self.roots.push(item);
        Ok(item)
    }

    fn match_sequence_pattern(
        &mut self,
        sequence: &ast::PatternMatchSequence,
        subject: i64,
    ) -> Result<bool, Flow> {
        if !Self::is_sequence_pattern_subject(subject) {
            return Ok(false);
        }
        let length_value = runtime_builtins::len(subject);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        let Some(length) = value::as_integer(length_value) else {
            return Err(raise_tag(
                ExcKind::TypeError,
                "sequence length is not an integer",
            ));
        };
        if length < 0 {
            return Err(raise_tag(
                ExcKind::ValueError,
                "__len__() should return >= 0",
            ));
        }
        let length = length as usize;
        let patterns = &sequence.patterns;
        let count = patterns.len();
        let star_index = patterns
            .iter()
            .position(|pattern| matches!(pattern, ast::Pattern::MatchStar(_)));
        let fixed = star_index.unwrap_or(count);
        match star_index {
            Some(index) => {
                let required = count - 1;
                if length < required {
                    return Ok(false);
                }
                if index > length {
                    return Ok(false);
                }
            }
            None if length != count => return Ok(false),
            None => {}
        }
        for (index, child) in patterns[..fixed].iter().enumerate() {
            let item = self.sequence_item(subject, index as i64)?;
            if !self.pattern_matches(child, item)? {
                return Ok(false);
            }
        }
        if let Some(star_index) = star_index {
            let after = count - star_index - 1;
            let suffix_start = length - after;
            if let ast::Pattern::MatchStar(star) = &patterns[star_index] {
                if let Some(name) = &star.name {
                    let mut rest_items = Vec::new();
                    for position in star_index..suffix_start {
                        let item = self.sequence_item(subject, position as i64)?;
                        rest_items.push(item);
                    }
                    let rest = value::list_new(rest_items);
                    self.roots.push(rest);
                    self.set_local(name.as_str(), rest);
                }
            }
            for offset in 0..after {
                let child = &patterns[star_index + 1 + offset];
                let position = suffix_start + offset;
                let item = self.sequence_item(subject, position as i64)?;
                if !self.pattern_matches(child, item)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn match_mapping_pattern(
        &mut self,
        mapping: &ast::PatternMatchMapping,
        subject: i64,
    ) -> Result<bool, Flow> {
        if value::mapping_pairs(subject).is_none() {
            return Ok(false);
        }
        let mut keys = Vec::with_capacity(mapping.keys.len());
        let mut values = Vec::with_capacity(mapping.keys.len());
        for key_expression in &mapping.keys {
            let key = self.eval(key_expression)?;
            self.roots.push(key);
            if container::unhashable_name(key).is_some() {
                return Err(raise_tag(
                    ExcKind::TypeError,
                    &container::dict_key_unhashable_message(key),
                ));
            }
            let Some(pairs) = value::mapping_pairs(subject) else {
                return Ok(false);
            };
            let Some(position) = container::dict_find(pairs, key) else {
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                return Ok(false);
            };
            if exc::pending() {
                return Err(Flow::Raise);
            }
            let item = pairs[position].1;
            self.roots.push(item);
            keys.push(key);
            values.push(item);
        }
        for (child, item) in mapping.patterns.iter().zip(values.iter().copied()) {
            if !self.pattern_matches(child, item)? {
                return Ok(false);
            }
        }
        if let Some(rest) = &mapping.rest {
            let Some(pairs) = value::mapping_pairs(subject) else {
                return Ok(false);
            };
            let mut rest_pairs = Vec::new();
            for &(stored_key, stored_value) in pairs {
                let mut matched = false;
                for key in &keys {
                    if container::equals(stored_key, *key) {
                        matched = true;
                        break;
                    }
                }
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                if !matched {
                    rest_pairs.push((stored_key, stored_value));
                }
            }
            let rest_dict = value::dict_new(rest_pairs);
            self.roots.push(rest_dict);
            self.set_local(rest.as_str(), rest_dict);
        }
        Ok(true)
    }

    fn match_class_pattern(
        &mut self,
        class: &ast::PatternMatchClass,
        subject: i64,
    ) -> Result<bool, Flow> {
        let class_expression = self.eval(&class.cls)?;
        self.roots.push(class_expression);
        let class_value = if value::as_class(class_expression).is_some() {
            class_expression
        } else if let Some(canonical) = value::builtin_type_class(class_expression) {
            self.roots.push(canonical);
            canonical
        } else {
            return Err(raise_tag(
                ExcKind::TypeError,
                "called match pattern must be a class",
            ));
        };
        let instance = runtime_builtins::isinstance(subject, class_value);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        if !value::truthy(instance) {
            return Ok(false);
        }
        let positional = class.patterns.len();
        if positional > 0 {
            let match_args = methods::getattr(
                class_value,
                b"__match_args__".as_ptr(),
                "__match_args__".len(),
            );
            if exc::pending() {
                if exc::pending_tag() == i64::from(ExcKind::AttributeError.tag()) {
                    exc::clear();
                    let class_name = value::class_display_name(class_value)
                        .unwrap_or_else(|| value::type_name(class_value));
                    return Err(raise_tag(
                        ExcKind::TypeError,
                        &format!(
                            "{class_name}() accepts 0 positional sub-patterns ({positional} given)"
                        ),
                    ));
                }
                return Err(Flow::Raise);
            }
            self.roots.push(match_args);
            let Some(names) = value::as_tuple(match_args) else {
                let class_name = value::class_display_name(class_value)
                    .unwrap_or_else(|| value::type_name(class_value));
                return Err(raise_tag(
                    ExcKind::TypeError,
                    &format!(
                        "{class_name}.__match_args__ must be a tuple (got {})",
                        value::type_name(match_args)
                    ),
                ));
            };
            if names.len() < positional {
                let class_name = value::class_display_name(class_value)
                    .unwrap_or_else(|| value::type_name(class_value));
                let suffix = if names.len() == 1 { "" } else { "s" };
                return Err(raise_tag(
                    ExcKind::TypeError,
                    &format!(
                        "{class_name}() accepts {} positional sub-pattern{suffix} ({positional} given)",
                        names.len()
                    ),
                ));
            }
            let mut attribute_names = Vec::with_capacity(positional);
            for name_value in &names[..positional] {
                let Some(name) = value::as_str(*name_value) else {
                    return Err(raise_tag(
                        ExcKind::TypeError,
                        &format!(
                            "__match_args__ elements must be strings (got {})",
                            value::type_name(*name_value)
                        ),
                    ));
                };
                attribute_names.push(name);
            }
            for (name, child) in attribute_names.into_iter().zip(&class.patterns) {
                let attribute = methods::getattr(subject, name.as_ptr(), name.len());
                if exc::pending() {
                    if exc::pending_tag() == i64::from(ExcKind::AttributeError.tag()) {
                        exc::clear();
                        return Ok(false);
                    }
                    return Err(Flow::Raise);
                }
                self.roots.push(attribute);
                if !self.pattern_matches(child, attribute)? {
                    return Ok(false);
                }
            }
        }
        for (attribute_name, child) in class.kwd_attrs.iter().zip(&class.kwd_patterns) {
            let name = attribute_name.as_str();
            let attribute = methods::getattr(subject, name.as_ptr(), name.len());
            if exc::pending() {
                if exc::pending_tag() == i64::from(ExcKind::AttributeError.tag()) {
                    exc::clear();
                    return Ok(false);
                }
                return Err(Flow::Raise);
            }
            self.roots.push(attribute);
            if !self.pattern_matches(child, attribute)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn eval_elements(&mut self, elements: &[ast::Expr]) -> Result<Vec<i64>, Flow> {
        let mut items = Vec::with_capacity(elements.len());
        for element in elements {
            match element {
                ast::Expr::Starred(starred) => {
                    let item = self.eval(&starred.value)?;
                    self.roots.push(item);
                    items.extend(self.iterate(item)?);
                }
                other => {
                    let item = self.eval(other)?;
                    self.roots.push(item);
                    items.push(item);
                }
            }
        }
        Ok(items)
    }

    fn eval_dict(&mut self, dict: &ast::ExprDict) -> EvalResult {
        let mut pairs: Vec<(i64, i64)> = Vec::with_capacity(dict.keys.len());
        for (key, value) in dict.keys.iter().zip(&dict.values) {
            match key {
                Some(expression) => {
                    let key = self.eval(expression)?;
                    self.roots.push(key);
                    let item = self.eval(value)?;
                    self.roots.push(item);
                    pairs.push((key, item));
                }
                None => {
                    let mapping = self.eval(value)?;
                    self.roots.push(mapping);
                    let Some(entries) = value::mapping_pairs(mapping) else {
                        return Err(type_error("a mapping is required after **"));
                    };
                    let entries = entries.to_vec();
                    for (key, item) in entries {
                        self.roots.push(key);
                        self.roots.push(item);
                        pairs.push((key, item));
                    }
                }
            }
        }
        let dict = value::dict_new(pairs);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        Ok(dict)
    }

    fn eval_joined_str(&mut self, parts: &[ast::Expr]) -> EvalResult {
        let mut out = String::new();
        for part in parts {
            match part {
                ast::Expr::Constant(constant) => match &constant.value {
                    ast::Constant::Str(text) => out.push_str(text),
                    other => out.push_str(&value::repr(self.constant(other))),
                },
                ast::Expr::FormattedValue(formatted) => {
                    let item = self.eval(&formatted.value)?;
                    self.roots.push(item);
                    let converted = match formatted.conversion {
                        ast::ConversionFlag::Str => runtime_builtins::to_str(item),
                        ast::ConversionFlag::Repr => runtime_builtins::to_repr(item),
                        ast::ConversionFlag::Ascii => runtime_builtins::to_ascii(item),
                        _ => item,
                    };
                    self.roots.push(converted);
                    let text = match &formatted.format_spec {
                        Some(specification) => {
                            let spec = self.eval(specification)?;
                            self.roots.push(spec);
                            let spec = runtime_builtins::to_str(spec);
                            self.roots.push(spec);
                            runtime_builtins::format_builtin(converted, spec, 0)
                        }
                        None => runtime_builtins::to_str(converted),
                    };
                    if exc::pending() {
                        return Err(Flow::Raise);
                    }
                    self.roots.push(text);
                    match value::as_str(text) {
                        Some(text) => out.push_str(text),
                        None => return Err(type_error("f-string component did not render to str")),
                    }
                }
                other => {
                    let item = self.eval(other)?;
                    self.roots.push(item);
                    let text = runtime_builtins::to_str(item);
                    if exc::pending() {
                        return Err(Flow::Raise);
                    }
                    self.roots.push(text);
                    if let Some(text) = value::as_str(text) {
                        out.push_str(text);
                    }
                }
            }
        }
        Ok(value::str_alloc(out))
    }

    /// Creates a lazy generator for `(element for ... generators)`.
    ///
    /// CPython evaluates the outermost iterable immediately (so a non-iterable
    /// raises at the genexp expression) and calls `iter()` on it; every other
    /// part runs when the generator resumes.
    fn make_genexp(&mut self, comprehension: &ast::ExprGeneratorExp) -> EvalResult {
        let Some(first) = comprehension.generators.first() else {
            return Err(raise_syntax("generator expression without a for clause"));
        };
        self.note_location(first.iter.range().start());
        let iterable = self.eval(&first.iter)?;
        self.roots.push(iterable);
        let iterator = iter::iter_new(iterable);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        self.roots.push(iterator);
        let envs = self.environment();
        let walrus = self.walrus_target();
        let id = register_def(
            DynDef::GenExp {
                generators: comprehension.generators.clone(),
                element: comprehension.elt.clone(),
            },
            "<genexpr>".to_string(),
            self.filename.clone(),
            self.source.clone(),
            self.templates.clone(),
            Vec::new(),
            0,
        );
        let mut args = Vec::with_capacity(5 + envs.len());
        args.push(int_value(envs.len() as i64));
        args.push(int_value(id as i64));
        args.push(self.globals);
        args.extend_from_slice(&envs);
        // Assignment expressions inside the generator body bind in the
        // enclosing function, not in the generator frame.
        args.push(walrus);
        args.push(iterator);
        let roots = crate::heap::root_values(&args);
        let created = value::fiber_generator_new(
            genexp_entry as *const () as usize,
            "<genexpr>".to_string(),
            args,
        );
        crate::heap::release_roots(roots);
        match created {
            Some(generator) => Ok(generator),
            None => {
                exc::raise_with_message(exc::RUNTIME_ERROR, "cannot allocate a generator stack");
                Err(Flow::Raise)
            }
        }
    }

    /// Runs a generator expression body: index 0 consumes the iterator built
    /// at creation, nested generators evaluate lazily and each produced
    /// element suspends the fiber.
    fn run_genexp(
        &mut self,
        generators: &[ast::Comprehension],
        index: usize,
        element: &ast::Expr,
        first: Option<i64>,
    ) -> ExecResult {
        if index == generators.len() {
            self.note_location(element.range().start());
            let item = self.eval(element)?;
            self.roots.push(item);
            let _ = crate::fiber::yield_value(item);
            if exc::pending() {
                return Err(Flow::Raise);
            }
            return Ok(());
        }
        let generator = &generators[index];
        let iterator = match (index, first) {
            (0, Some(iterator)) => iterator,
            _ => {
                self.note_location(generator.iter.range().start());
                let iterable = self.eval(&generator.iter)?;
                self.roots.push(iterable);
                let iterator = iter::iter_new(iterable);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                iterator
            }
        };
        self.roots.push(iterator);
        loop {
            let mark = self.roots.mark();
            // An exception from `__next__` belongs to the iterable
            // expression, even after an element evaluation moved the
            // published location.
            self.note_location(generator.iter.range().start());
            let item = self.next_item(iterator)?;
            let Some(item) = item else {
                self.roots.truncate(mark);
                break;
            };
            self.assign(&generator.target, item)?;
            let mut keep = true;
            for condition in &generator.ifs {
                let test = self.eval(condition)?;
                self.roots.push(test);
                if !value::truthy(test) {
                    keep = false;
                    break;
                }
            }
            if keep {
                self.run_genexp(generators, index + 1, element, None)?;
            }
            self.roots.truncate(mark);
        }
        Ok(())
    }

    fn eval_comprehension(
        &mut self,
        generators: &[ast::Comprehension],
        kind: CompKind,
    ) -> EvalResult {
        if generators.is_empty() {
            return Err(raise_syntax("comprehension without a generator"));
        }
        let output = match &kind {
            CompKind::List(_) => value::list_new(Vec::new()),
            CompKind::Set(_) => value::set_new(Vec::new()),
            CompKind::Dict(_, _) => value::dict_new(Vec::new()),
        };
        self.roots.push(output);
        // CPython evaluates the outermost iterable in the enclosing scope
        // (this is what lets `class C: l = [...]; items = [x for x in l]`
        // resolve `l`), and runs every other part in the comprehension frame.
        let mut first = None;
        let outermost = &generators[0];
        if !outermost.is_async {
            self.note_location(outermost.iter.range().start());
            let iterable = self.eval(&outermost.iter)?;
            self.roots.push(iterable);
            let iterator = iter::iter_new(iterable);
            if exc::pending() {
                return Err(Flow::Raise);
            }
            self.roots.push(iterator);
            first = Some(iterator);
        }
        let envs = self.environment();
        let walrus = self.walrus_target();
        let locals = value::dict_new(Vec::new());
        // A comprehension runs in its own scope: bindings do not leak into the
        // enclosing namespace, while assignment expressions inherit the
        // enclosing scope's target (PEP 572).
        let mut inner = Interp::new(
            self.globals,
            locals,
            None,
            (envs, None),
            self.filename.clone(),
            false,
            self.templates.clone(),
        );
        inner.scope = InterpScope::Comprehension;
        inner.walrus = walrus;
        inner.source = self.source.clone();
        inner.frame_name = self.frame_name.clone();
        inner.roots.push(output);
        if let Some(iterator) = first {
            inner.roots.push(iterator);
        }
        inner.run_comprehension(generators, 0, &kind, output, first)?;
        if exc::pending() {
            return Err(Flow::Raise);
        }
        Ok(output)
    }

    fn run_comprehension(
        &mut self,
        generators: &[ast::Comprehension],
        index: usize,
        kind: &CompKind,
        output: i64,
        first: Option<i64>,
    ) -> ExecResult {
        if index == generators.len() {
            match kind {
                CompKind::List(element) => {
                    self.note_location(element.range().start());
                    let item = self.eval(element)?;
                    self.roots.push(item);
                    let _ = container::list_append(output, item);
                }
                CompKind::Set(element) => {
                    self.note_location(element.range().start());
                    let item = self.eval(element)?;
                    self.roots.push(item);
                    let _ = container::set_add(output, item);
                }
                CompKind::Dict(key, value) => {
                    self.note_location(key.range().start());
                    let key = self.eval(key)?;
                    self.roots.push(key);
                    self.note_location(value.range().start());
                    let item = self.eval(value)?;
                    self.roots.push(item);
                    let _ = container::dict_set(output, key, item);
                }
            }
            if exc::pending() {
                return Err(Flow::Raise);
            }
            return Ok(());
        }
        let generator = &generators[index];
        let iterator = match (index, first) {
            (0, Some(iterator)) => iterator,
            _ => {
                self.note_location(generator.iter.range().start());
                let iterable = self.eval(&generator.iter)?;
                self.roots.push(iterable);
                let iterator = if generator.is_async {
                    let iterator = methods::call(
                        iterable,
                        b"__aiter__".as_ptr(),
                        "__aiter__".len(),
                        0,
                        std::ptr::null(),
                    );
                    if exc::pending() {
                        return Err(Flow::Raise);
                    }
                    iterator
                } else {
                    iter::iter_new(iterable)
                };
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                iterator
            }
        };
        self.roots.push(iterator);
        loop {
            // An exception from `__next__` belongs to the iterable
            // expression, even after an element evaluation moved the
            // published location.
            self.note_location(generator.iter.range().start());
            let item = if generator.is_async {
                self.next_async_item(iterator)?
            } else {
                self.next_item(iterator)?
            };
            let Some(item) = item else {
                break;
            };
            self.assign(&generator.target, item)?;
            let mut keep = true;
            for condition in &generator.ifs {
                let test = self.eval(condition)?;
                self.roots.push(test);
                if !value::truthy(test) {
                    keep = false;
                    break;
                }
            }
            if keep {
                self.run_comprehension(generators, index + 1, kind, output, None)?;
            }
        }
        Ok(())
    }

    fn next_item(&mut self, iterator: i64) -> Result<Option<i64>, Flow> {
        let item = iter::next_value(iterator, value::NONE, false);
        if exc::pending() {
            if exc::pending_tag() == ExcKind::StopIteration.tag() as i64 {
                exc::clear();
                return Ok(None);
            }
            return Err(Flow::Raise);
        }
        Ok(Some(item))
    }

    fn iterate(&mut self, value: i64) -> Result<Vec<i64>, Flow> {
        self.roots.push(value);
        let iterator = iter::iter_new(value);
        if exc::pending() {
            return Err(Flow::Raise);
        }
        self.roots.push(iterator);
        let mut items = Vec::new();
        while let Some(item) = self.next_item(iterator)? {
            self.roots.push(item);
            items.push(item);
        }
        Ok(items)
    }

    fn subscript(&mut self, object: i64, slice: &ast::Expr) -> EvalResult {
        match slice {
            ast::Expr::Slice(slice) => {
                let lower = self.eval_opt(&slice.lower)?;
                self.roots.push(lower);
                let upper = self.eval_opt(&slice.upper)?;
                self.roots.push(upper);
                let step = self.eval_opt(&slice.step)?;
                self.roots.push(step);
                let result = container::slice(object, lower, upper, step);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(result)
            }
            other => {
                let index = self.eval(other)?;
                self.roots.push(index);
                let result = container::subscript(object, index);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(result)
            }
        }
    }

    fn subscript_index(&mut self, object: i64, slice: &ast::Expr) -> EvalResult {
        match slice {
            ast::Expr::Slice(slice) => {
                let lower = self.eval_opt(&slice.lower)?;
                self.roots.push(lower);
                let upper = self.eval_opt(&slice.upper)?;
                self.roots.push(upper);
                let step = self.eval_opt(&slice.step)?;
                self.roots.push(step);
                let result = runtime_builtins::slice_new(&[lower, upper, step]);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                let _ = object;
                Ok(result)
            }
            other => self.eval(other),
        }
    }

    fn eval_opt(&mut self, expression: &Option<Box<ast::Expr>>) -> EvalResult {
        match expression {
            Some(expression) => self.eval(expression),
            None => Ok(value::NONE),
        }
    }

    // -- assignment -------------------------------------------------------

    fn assign(&mut self, target: &ast::Expr, item: i64) -> ExecResult {
        match target {
            ast::Expr::Name(name) => {
                self.bind(&name.id, item);
                Ok(())
            }
            ast::Expr::Tuple(tuple) => self.assign_sequence(&tuple.elts, item),
            ast::Expr::List(list) => self.assign_sequence(&list.elts, item),
            ast::Expr::Starred(starred) => self.assign(&starred.value, item),
            ast::Expr::Attribute(attribute) => {
                let object = self.eval(&attribute.value)?;
                self.roots.push(object);
                self.roots.push(item);
                let _ =
                    methods::setattr(object, attribute.attr.as_ptr(), attribute.attr.len(), item);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(())
            }
            ast::Expr::Subscript(subscript) => {
                let object = self.eval(&subscript.value)?;
                self.roots.push(object);
                let index = self.subscript_index(object, &subscript.slice)?;
                self.roots.push(index);
                self.roots.push(item);
                let _ = container::subscript_set(object, index, item);
                if exc::pending() {
                    return Err(Flow::Raise);
                }
                Ok(())
            }
            _ => Err(raise_syntax("cannot assign to this expression")),
        }
    }

    fn assign_sequence(&mut self, targets: &[ast::Expr], item: i64) -> ExecResult {
        let star = targets
            .iter()
            .position(|target| matches!(target, ast::Expr::Starred(_)));
        let values = self.iterate(item)?;
        match star {
            None => {
                if values.len() != targets.len() {
                    return Err(raise_tag(
                        ExcKind::ValueError,
                        if values.len() < targets.len() {
                            "not enough values to unpack"
                        } else {
                            "too many values to unpack"
                        },
                    ));
                }
                for (target, value) in targets.iter().zip(&values) {
                    self.assign(target, *value)?;
                }
                Ok(())
            }
            Some(position) => {
                let after = targets.len() - position - 1;
                if values.len() < position + after {
                    return Err(raise_tag(
                        ExcKind::ValueError,
                        "not enough values to unpack",
                    ));
                }
                for (target, value) in targets[..position].iter().zip(&values[..position]) {
                    self.assign(target, *value)?;
                }
                let middle = &values[position..values.len() - after];
                let mut items = Vec::with_capacity(middle.len());
                for value in middle {
                    self.roots.push(*value);
                    items.push(*value);
                }
                let list = value::list_new(items);
                self.roots.push(list);
                if let ast::Expr::Starred(starred) = &targets[position] {
                    self.assign(&starred.value, list)?;
                }
                for (target, value) in targets[position + 1..]
                    .iter()
                    .zip(&values[values.len() - after..])
                {
                    self.assign(target, *value)?;
                }
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Operator mapping
// ---------------------------------------------------------------------------

fn binop_code(operator: ast::Operator) -> u32 {
    let operation = match operator {
        ast::Operator::Add => BinOp::Add,
        ast::Operator::Sub => BinOp::Sub,
        ast::Operator::Mult => BinOp::Mul,
        ast::Operator::MatMult => BinOp::MatMul,
        ast::Operator::Div => BinOp::Div,
        ast::Operator::Mod => BinOp::Mod,
        ast::Operator::Pow => BinOp::Pow,
        ast::Operator::LShift => BinOp::Shl,
        ast::Operator::RShift => BinOp::Shr,
        ast::Operator::BitOr => BinOp::BitOr,
        ast::Operator::BitXor => BinOp::BitXor,
        ast::Operator::BitAnd => BinOp::BitAnd,
        ast::Operator::FloorDiv => BinOp::FloorDiv,
    };
    operation.code()
}

fn compare_code(operator: ast::CmpOp) -> u32 {
    let operation = match operator {
        ast::CmpOp::Eq => BinOp::Eq,
        ast::CmpOp::NotEq => BinOp::Ne,
        ast::CmpOp::Lt => BinOp::Lt,
        ast::CmpOp::LtE => BinOp::Le,
        ast::CmpOp::Gt => BinOp::Gt,
        ast::CmpOp::GtE => BinOp::Ge,
        ast::CmpOp::Is => BinOp::Is,
        ast::CmpOp::IsNot => BinOp::IsNot,
        ast::CmpOp::In => BinOp::In,
        ast::CmpOp::NotIn => BinOp::NotIn,
    };
    operation.code()
}

fn unop_code(operator: ast::UnaryOp) -> u32 {
    let operation = match operator {
        ast::UnaryOp::Invert => UnOp::Invert,
        ast::UnaryOp::Not => UnOp::Not,
        ast::UnaryOp::UAdd => UnOp::Pos,
        ast::UnaryOp::USub => UnOp::Neg,
    };
    operation.code()
}

/// Fiber entry point for a generator expression created by the runtime
/// compiler. The argument buffer is `[env_count, def_id, globals, env0..,
/// walrus_scope, outermost_iterator]`; the def table owns the AST, so the
/// buffer only roots live values.
extern "C" fn genexp_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber trampoline passes the argument buffer of the fiber
    // object; it outlives this call.
    let (id, globals, envs, walrus, iterator) = unsafe {
        let env_count = value::as_integer(*argv).unwrap_or(0).max(0) as usize;
        let id = value::as_integer(*argv.add(1)).unwrap_or(-1);
        let globals = *argv.add(2);
        let mut envs = Vec::with_capacity(env_count);
        for index in 0..env_count {
            envs.push(*argv.add(3 + index));
        }
        let walrus = *argv.add(3 + env_count);
        let iterator = *argv.add(4 + env_count);
        (id, globals, envs, walrus, iterator)
    };
    let entry = {
        let defs = defs_lock();
        if id < 0 {
            None
        } else {
            defs.get(id as usize).cloned()
        }
    };
    let Some(entry) = entry else {
        return exc::raise_with_message(exc::RUNTIME_ERROR, "unknown generator expression body");
    };
    let DynDef::GenExp {
        generators,
        element,
    } = &entry.def
    else {
        return exc::raise_with_message(
            exc::RUNTIME_ERROR,
            "generator expression body is not a genexp",
        );
    };
    let locals = value::dict_new(Vec::new());
    let mut interp = Interp::new(
        globals,
        locals,
        None,
        (envs, None),
        entry.filename.clone(),
        false,
        entry.templates.clone(),
    );
    interp.source = entry.source.clone();
    interp.frame_name = entry.name.clone();
    interp.scope = InterpScope::Comprehension;
    interp.walrus = walrus;
    interp.roots.push(walrus);
    interp.roots.push(iterator);
    match interp.run_genexp(generators, 0, element, Some(iterator)) {
        Ok(()) => value::NONE,
        // The pending exception is recorded by the fiber trampoline.
        Err(_) => value::NONE,
    }
}

// ---------------------------------------------------------------------------
// Unit execution
// ---------------------------------------------------------------------------

fn parse_mode(mode: UnitMode) -> Mode {
    match mode {
        UnitMode::Exec => Mode::Module,
        UnitMode::Eval => Mode::Expression,
        UnitMode::Single => Mode::Interactive,
    }
}

fn run_unit(unit: &Unit, globals_ns: i64, locals_ns: i64, mirror: Option<String>) -> EvalResult {
    let mut interp = Interp::new(
        globals_ns,
        locals_ns,
        mirror,
        (Vec::new(), None),
        unit.filename.clone(),
        unit.mode == UnitMode::Single,
        unit.templates.clone(),
    );
    interp.source = Arc::new(unit.source.clone());
    interp.frame_name = "<module>".to_string();
    interp.scope = InterpScope::Module;
    match &unit.module {
        ast::Mod::Module(module) => {
            interp.exec_stmts(&module.body)?;
            Ok(value::NONE)
        }
        ast::Mod::Interactive(module) => {
            interp.exec_stmts(&module.body)?;
            Ok(interp.last_value)
        }
        ast::Mod::Expression(expression) => {
            interp.note_location(expression.body.range().start());
            interp.eval(&expression.body)
        }
        _ => Ok(value::NONE),
    }
}

fn run_source(
    text: &str,
    mode: UnitMode,
    filename: &str,
    globals_ns: i64,
    locals_ns: i64,
    mirror: Option<String>,
) -> EvalResult {
    if let Some(issue) = compiler_lexical_issue(text, filename) {
        raise_issue(&issue, filename);
        return Err(Flow::Raise);
    }
    let (module, templates) = match parse_checked_full(text, mode, filename, false, false) {
        Ok(parsed) => parsed,
        Err(issue) => {
            raise_issue(&issue, filename);
            return Err(Flow::Raise);
        }
    };
    let unit = Unit {
        mode,
        filename: filename.to_string(),
        first_line: 1,
        flags: 0,
        module,
        source: text.to_string(),
        templates,
    };
    run_unit(&unit, globals_ns, locals_ns, mirror)
}

/// Namespaces an interpreter activation supplies to a nested `exec`/`eval`
/// call that omitted them.
struct CallerScope {
    globals: i64,
    locals: i64,
    mirror: Option<String>,
}

/// Resolves `exec`/`eval` namespace arguments to `(globals, locals, mirror)`.
///
/// `mirror` is the module key whose global store must observe new bindings;
/// it is set only when the caller did not pass an explicit globals mapping,
/// matching CPython's "use the caller's globals" default. `scope` is the
/// runtime evaluator activation making the call (if any), which replaces the
/// frame-based defaults a generated caller would use.
fn resolve_namespaces(
    globals_arg: i64,
    locals_arg: i64,
    builtin: &str,
    scope: Option<&CallerScope>,
) -> Result<(i64, i64, Option<String>), i64> {
    // CPython accepts a `dict` subclass as the globals mapping; its
    // `__missing__` hook participates in global name resolution.
    if globals_arg != value::NONE && !is_namespace_mapping(globals_arg) {
        return Err(exc::raise_with_message(
            ExcKind::TypeError.tag(),
            &format!(
                "{builtin}() globals must be a dict, not '{}'",
                value::type_name(globals_arg)
            ),
        ));
    }
    if locals_arg != value::NONE && !is_namespace_mapping(locals_arg) {
        return Err(exc::raise_with_message(
            ExcKind::TypeError.tag(),
            &format!(
                "{builtin}() locals must be a mapping, not '{}'",
                value::type_name(locals_arg)
            ),
        ));
    }
    let (globals_ns, mirror) = if globals_arg == value::NONE {
        match scope {
            Some(scope) => (scope.globals, scope.mirror.clone()),
            None => match crate::exc::frame_module_at(0) {
                Some(module) => (globals::view(&module), Some(module)),
                None => (value::dict_new(Vec::new()), None),
            },
        }
    } else {
        (globals_arg, None)
    };
    let locals_ns = if locals_arg != value::NONE {
        locals_arg
    } else if globals_arg == value::NONE {
        // CPython's frame rule: `eval(source)` / `exec(source)` with no
        // explicit namespaces see the caller's globals *and locals*. A
        // runtime-evaluator caller supplies a snapshot for function-like
        // frames; a generated caller supplies its innermost activation.
        match scope {
            Some(scope) => scope.locals,
            None => crate::exc::frame_at(0)
                .map(|frame| crate::exc::frame_locals(&frame))
                .unwrap_or(globals_ns),
        }
    } else {
        // `eval(source, globals)`: locals default to the same mapping.
        globals_ns
    };
    Ok((globals_ns, locals_ns, mirror))
}

// ---------------------------------------------------------------------------
// Builtins entry points
// ---------------------------------------------------------------------------

/// `compile(..., PyCF_ONLY_AST)`: returns the runtime `ast` tree for the
/// source instead of a code object.
fn compile_only_ast(text: &str, filename: &str, mode: UnitMode) -> i64 {
    let source = value::str_alloc(text.to_string());
    let filename_value = value::str_alloc(filename.to_string());
    let mode_value = value::str_alloc(
        if mode == UnitMode::Eval {
            "eval"
        } else {
            "exec"
        }
        .to_string(),
    );
    let roots = heap::root_values(&[source, filename_value, mode_value]);
    let parsed = crate::modules::ast::call("parse", &[source, filename_value, mode_value]);
    if exc::pending() || mode != UnitMode::Single {
        heap::release_roots(roots);
        return parsed;
    }
    // `single` compiles to an `ast.Interactive` module node.
    let body = value::instance_attr(parsed, "body");
    let Some(body) = body else {
        heap::release_roots(roots);
        return parsed;
    };
    let Some(class) = interactive_ast_class() else {
        heap::release_roots(roots);
        return parsed;
    };
    let values = heap::root_values(&[parsed, body, class]);
    let node = value::instance_new(class);
    let node_root = heap::root_values(std::slice::from_ref(&node));
    value::instance_setattr(node, "body".to_string(), body);
    heap::release_roots(node_root);
    heap::release_roots(values);
    heap::release_roots(roots);
    node
}

/// The `ast.Interactive` class, created on first use (the runtime AST surface
/// does not predefine it because `ast.parse` never returns one).
fn interactive_ast_class() -> Option<i64> {
    if let Some(class) = globals::registry_get("compile.ast_interactive") {
        if value::as_class(class).is_some() {
            return Some(class);
        }
    }
    let base = crate::modules::ast::class_value("ast", "AST")?;
    let roots = heap::root_values(&[base]);
    let class = value::class_new("Interactive".to_string(), base, Vec::new());
    heap::release_roots(roots);
    heap::add_thread_root(class);
    globals::registry_set("compile.ast_interactive", class);
    globals::set_attribute_override("ast", "Interactive", class);
    Some(class)
}

/// Resolves the `_IncompleteInputError` builtin class the standard library's
/// `codeop` catches, if the exception registry provides it.
fn incomplete_input_class() -> Option<i64> {
    if let Some(class) = globals::lookup("builtins", "_IncompleteInputError") {
        if value::as_class(class).is_some() {
            return Some(class);
        }
    }
    let class = crate::modules::builtins::constant("_IncompleteInputError");
    if exc::pending() {
        exc::clear();
        return None;
    }
    value::as_class(class).is_some().then_some(class)
}

/// Raises `_IncompleteInputError("incomplete input")`; falls back to a plain
/// `SyntaxError` when the class has not been registered.
fn raise_incomplete_input(issue: &Issue, filename: &str) -> i64 {
    let message = "incomplete input";
    if let Some(class) = incomplete_input_class() {
        let message_value = value::str_alloc(message.to_string());
        let roots = heap::root_values(&[class, message_value]);
        let args = [message_value];
        let instance = runtime_builtins::call(class, 1, args.as_ptr());
        heap::release_roots(roots);
        if !exc::pending() {
            return exc::raise_value(instance);
        }
        exc::clear();
    }
    let mut fallback = Issue::syntax(message);
    fallback.line = issue.line;
    fallback.offset = issue.offset;
    fallback.end_line = issue.end_line;
    fallback.end_offset = issue.end_offset;
    fallback.text = issue.text.clone();
    raise_issue(&fallback, filename)
}

/// CPython's interactive-mode (`compile(..., "single")`) rules the LALR grammar
/// leaves to the compiler: exactly one top-level statement, and a `DEDENT` at
/// end of input only if `PyCF_DONT_IMPLY_DEDENT` is clear.
fn single_mode_issue(module: &ast::Mod, text: &str, flags: i64) -> Option<Issue> {
    let ast::Mod::Interactive(interactive) = module else {
        return None;
    };
    if interactive.body.len() > 1 {
        // A `;`-separated line is one statement list; a second logical line is
        // a second statement.
        let first = &interactive.body[0];
        let second = &interactive.body[1];
        let first_line = line_column_of(text, byte_offset(first.range().start())).0;
        let second_line = line_column_of(text, byte_offset(second.range().start())).0;
        if second_line != first_line {
            let message = if is_compound_statement(first) {
                "invalid syntax"
            } else {
                "multiple statements found while compiling a single statement"
            };
            return Some(Issue::syntax(message).at(text, second.range()));
        }
    }
    let last = interactive.body.last()?;
    // Without an implied final newline CPython's tokenizer reports a compound
    // statement that ends at EOF as incomplete input (or generic invalid
    // syntax when incomplete input is not allowed).
    if flags & PYCF_DONT_IMPLY_DEDENT == 0 || text.ends_with('\n') || !is_compound_statement(last) {
        return None;
    }
    let line = 1 + text.matches('\n').count();
    let column = text.rsplit('\n').next().unwrap_or("").chars().count();
    let mut issue = Issue::syntax("invalid syntax");
    issue.incomplete = flags & PYCF_ALLOW_INCOMPLETE_INPUT != 0;
    issue.line = line;
    issue.offset = Some(column + 1);
    issue.end_line = Some(line);
    issue.end_offset = Some(column + 2);
    issue.text = source_line_text(text, line);
    Some(issue)
}

/// Whether `statement` owns a suite (so interactive mode needs the implied
/// final newline to close it).
fn is_compound_statement(statement: &ast::Stmt) -> bool {
    matches!(
        statement,
        ast::Stmt::FunctionDef(_)
            | ast::Stmt::AsyncFunctionDef(_)
            | ast::Stmt::ClassDef(_)
            | ast::Stmt::If(_)
            | ast::Stmt::While(_)
            | ast::Stmt::For(_)
            | ast::Stmt::AsyncFor(_)
            | ast::Stmt::With(_)
            | ast::Stmt::AsyncWith(_)
            | ast::Stmt::Try(_)
            | ast::Stmt::TryStar(_)
            | ast::Stmt::Match(_)
    )
}

/// `compile(source, filename, mode, flags=0, dont_inherit=False, optimize=-1)`.
///
/// Returns a real code object whose metadata reflects the source. The AST is
/// retained in the process-wide unit table so `exec`/`eval` can execute it.
pub(crate) fn builtin_compile(args: &[i64]) -> i64 {
    if args.len() < 3 || args.len() > 6 {
        return exc::raise_with_message(
            ExcKind::TypeError.tag(),
            &format!(
                "compile() takes 3 to 6 positional arguments ({} given)",
                args.len()
            ),
        );
    }
    let text = match source_text(args[0]) {
        Ok(text) => text,
        Err(error) => return report_source_error(error),
    };
    let Some(filename) = value::as_str(args[1]) else {
        return exc::raise_with_message(
            ExcKind::TypeError.tag(),
            &format!(
                "compile() arg 2 must be a string, not '{}'",
                value::type_name(args[1])
            ),
        );
    };
    let Some(mode_text) = value::as_str(args[2]) else {
        return exc::raise_with_message(
            ExcKind::TypeError.tag(),
            &format!(
                "compile() arg 3 must be a string, not '{}'",
                value::type_name(args[2])
            ),
        );
    };
    let mode = match mode_text {
        "exec" => UnitMode::Exec,
        "eval" => UnitMode::Eval,
        "single" => UnitMode::Single,
        other => {
            return exc::raise_with_message(
                ExcKind::ValueError.tag(),
                &format!("compile() mode must be 'exec', 'eval' or 'single', not '{other}'"),
            )
        }
    };
    let flags = if args.len() > 3 && args[3] != value::NONE {
        // `flags` goes through `PyNumber_Index`: an object with `__index__`
        // (test_call's `IntWithDict`) is accepted even when it is not an
        // exact `int`.
        match container::index_bigint(args[3]) {
            Ok(Some(value)) => match i64::try_from(value) {
                Ok(flags) => flags,
                Err(_) => {
                    return exc::raise_with_message(
                        ExcKind::OverflowError.tag(),
                        "compile(): flags do not fit in a C long",
                    )
                }
            },
            Ok(None) => {
                return exc::raise_with_message(
                    ExcKind::TypeError.tag(),
                    &format!(
                        "compile() arg 4 must be an integer, not '{}'",
                        value::type_name(args[3])
                    ),
                )
            }
            Err(()) => return value::NONE,
        }
    } else {
        0
    };
    if flags < 0 {
        return exc::raise_with_message(ExcKind::ValueError.tag(), "compile(): unrecognised flags");
    }
    // `dont_inherit` affects only inherited `__future__` flags; the runtime
    // never inherits them implicitly. It still binds and coerces like CPython.
    let _dont_inherit = args
        .get(4)
        .map(|item| value::truthy(*item))
        .unwrap_or(false);
    if let Some(optimize) = args.get(5) {
        if *optimize != value::NONE {
            // `optimize` is also `PyNumber_Index`-converted.
            let level = match container::index_bigint(*optimize) {
                Ok(Some(value)) => match i64::try_from(value) {
                    Ok(level) => level,
                    Err(_) => {
                        return exc::raise_with_message(
                            ExcKind::OverflowError.tag(),
                            "compile(): optimize does not fit in a C long",
                        )
                    }
                },
                Ok(None) => {
                    return exc::raise_with_message(
                        ExcKind::TypeError.tag(),
                        &format!(
                            "'{}' object cannot be interpreted as an integer",
                            value::type_name(*optimize)
                        ),
                    )
                }
                Err(()) => return value::NONE,
            };
            if !(-1..=2).contains(&level) {
                return exc::raise_with_message(
                    ExcKind::ValueError.tag(),
                    "compile(): invalid optimize value",
                );
            }
        }
    }
    // Invalid escape sequences warn during tokenization, even when the source
    // is otherwise invalid.
    if let Some(issue) = compiler_lexical_issue(&text, filename) {
        return raise_issue(&issue, filename);
    }
    if flags & PYCF_ONLY_AST != 0 {
        return compile_only_ast(&text, filename, mode);
    }
    let barry_flag = flags & CO_FUTURE_BARRY_AS_BDFL != 0;
    let allow_top_level_await = flags & PYCF_ALLOW_TOP_LEVEL_AWAIT != 0;
    let (module, templates) =
        match parse_checked_full(&text, mode, filename, barry_flag, allow_top_level_await) {
            Ok(parsed) => parsed,
            Err(issue) => {
                if issue.incomplete && flags & PYCF_ALLOW_INCOMPLETE_INPUT != 0 {
                    return raise_incomplete_input(&issue, filename);
                }
                return raise_issue(&issue, filename);
            }
        };
    if mode == UnitMode::Single {
        if let Some(issue) = single_mode_issue(&module, &text, flags) {
            if issue.incomplete && flags & PYCF_ALLOW_INCOMPLETE_INPUT != 0 {
                return raise_incomplete_input(&issue, filename);
            }
            return raise_issue(&issue, filename);
        }
    }
    let key = CompileKey {
        source: text.clone(),
        filename: filename.to_string(),
        mode,
        flags: flags & !(PYCF_DONT_IMPLY_DEDENT | PYCF_ALLOW_INCOMPLETE_INPUT),
    };
    store_unit_cached(
        Unit {
            source: text.clone(),
            mode,
            filename: filename.to_string(),
            first_line: 1,
            flags,
            module,
            templates,
        },
        Some(key),
    )
}

/// `exec(source, globals=None, locals=None, /, *, closure=None)`.
pub(crate) fn builtin_exec(args: &[i64]) -> i64 {
    exec_impl(args, None)
}

/// A code object the runtime cannot execute because it has no registered
/// source unit.
///
/// `compile()` results are always registered; code objects materialised from
/// generated functions (`f.__code__`) carry no source, and `code.replace()`
/// aliases are registered on discovery. This is the last-resort diagnostic.
fn unsupported_code_object(builtin: &str, code: i64) -> i64 {
    let has_source = value::as_code(code)
        .and_then(|state| state.source.as_ref())
        .is_some();
    let detail = if has_source {
        "it is not registered with the runtime compiler"
    } else {
        "the runtime does not retain the source of code compiled ahead of time, so executing it is unsupported"
    };
    exc::raise_with_message(
        ExcKind::TypeError.tag(),
        &format!(
            "{builtin}(): cannot execute this code object: {detail} \
             (compile() produces executable code objects)"
        ),
    )
}

fn exec_impl(args: &[i64], scope: Option<&CallerScope>) -> i64 {
    if args.is_empty() || args.len() > 4 {
        return exc::raise_with_message(
            ExcKind::TypeError.tag(),
            &format!(
                "exec() takes 1 to 4 positional arguments ({} given)",
                args.len()
            ),
        );
    }
    if args.len() > 3 && args[3] != value::NONE {
        return exc::raise_with_message(
            ExcKind::TypeError.tag(),
            "closure can only be used when source is a code object",
        );
    }
    let globals_arg = args.get(1).copied().unwrap_or(value::NONE);
    let locals_arg = args.get(2).copied().unwrap_or(value::NONE);
    let (globals_ns, locals_ns, mirror) =
        match resolve_namespaces(globals_arg, locals_arg, "exec", scope) {
            Ok(namespaces) => namespaces,
            Err(raised) => return raised,
        };
    // Keep both namespaces (and a frame locals snapshot) alive across parsing
    // and execution; `run_unit` roots them only after the source is parsed.
    let roots = heap::root_values(&[globals_ns, locals_ns]);
    if globals_arg != value::NONE {
        // CPython installs the builtins namespace in a caller-supplied globals
        // mapping when it is missing; new code resolves builtins through it.
        inject_builtins(globals_ns);
    }
    let result = if value::as_code(args[0]).is_some() {
        match unit_for_code(args[0]) {
            Some(unit) => run_unit(&unit, globals_ns, locals_ns, mirror),
            None => return unsupported_code_object("exec", args[0]),
        }
    } else {
        match source_text(args[0]) {
            Ok(text) => run_source(
                &text,
                UnitMode::Exec,
                "<string>",
                globals_ns,
                locals_ns,
                mirror,
            ),
            Err(error) => {
                let _ = report_source_error(error);
                Err(Flow::Raise)
            }
        }
    };
    heap::release_roots(roots);
    match result {
        Ok(_) | Err(Flow::Return(_)) => value::NONE,
        Err(_) => value::NONE,
    }
}

/// `eval(source, globals=None, locals=None)`.
pub(crate) fn builtin_eval(args: &[i64]) -> i64 {
    eval_impl(args, None)
}

fn eval_impl(args: &[i64], scope: Option<&CallerScope>) -> i64 {
    if args.is_empty() || args.len() > 3 {
        return exc::raise_with_message(
            ExcKind::TypeError.tag(),
            &format!(
                "eval() takes 1 to 3 positional arguments ({} given)",
                args.len()
            ),
        );
    }
    let globals_arg = args.get(1).copied().unwrap_or(value::NONE);
    let locals_arg = args.get(2).copied().unwrap_or(value::NONE);
    let (globals_ns, locals_ns, mirror) =
        match resolve_namespaces(globals_arg, locals_arg, "eval", scope) {
            Ok(namespaces) => namespaces,
            Err(raised) => return raised,
        };
    // Keep both namespaces (and a frame locals snapshot) alive across parsing
    // and execution; `run_unit` roots them only after the source is parsed.
    let roots = heap::root_values(&[globals_ns, locals_ns]);
    if globals_arg != value::NONE {
        // CPython installs the builtins namespace in a caller-supplied globals
        // mapping when it is missing; new code resolves builtins through it.
        inject_builtins(globals_ns);
    }
    let result = if value::as_code(args[0]).is_some() {
        match unit_for_code(args[0]) {
            Some(unit) => run_unit(&unit, globals_ns, locals_ns, mirror),
            None => return unsupported_code_object("eval", args[0]),
        }
    } else {
        match source_text(args[0]) {
            Ok(text) => run_source(
                &text,
                UnitMode::Eval,
                "<string>",
                globals_ns,
                locals_ns,
                mirror,
            ),
            Err(error) => {
                let _ = report_source_error(error);
                Err(Flow::Raise)
            }
        }
    };
    heap::release_roots(roots);
    match result {
        Ok(item) | Err(Flow::Return(item)) => item,
        Err(_) => value::NONE,
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    fn rejection(source: &str) -> Issue {
        parse_checked(source, UnitMode::Exec, "<test>", false)
            .expect_err("source should be rejected")
    }

    fn accepts(source: &str) {
        parse_checked(source, UnitMode::Exec, "<test>", false).expect("source should compile");
    }

    #[test]
    fn augmented_assignment_rejects_containers() {
        let issue = rejection("x, b += 3");
        assert_eq!(
            issue.message,
            "'tuple' is an illegal expression for augmented assignment"
        );
        let issue = rejection("[a, b] += 1, 2");
        assert_eq!(
            issue.message,
            "'list' is an illegal expression for augmented assignment"
        );
    }

    #[test]
    fn assignment_rejects_comprehensions() {
        let source = "{x: y for y, x in ((1, 2), (3, 4))} = 5";
        assert!(rejection(source)
            .message
            .starts_with("cannot assign to dict comprehension"));
        let source = "{x: y for y, x in ((1, 2), (3, 4))} += 5";
        assert_eq!(
            rejection(source).message,
            "'dict comprehension' is an illegal expression for augmented assignment"
        );
    }

    #[test]
    fn with_statement_rejects_none_targets() {
        for source in [
            "with x as None: pass",
            "with x as (a, None): pass",
            "with x as (None,): pass",
        ] {
            assert_eq!(rejection(source).message, "cannot assign to None");
        }
    }

    #[test]
    fn except_star_rejects_loop_control() {
        let message = "'break', 'continue' and 'return' cannot appear in an except* block";
        for source in [
            "try:\n pass\nexcept* Exception:\n break\n",
            "try:\n pass\nexcept* Exception:\n continue\n",
            "def f():\n try:\n  pass\n except* Exception:\n  return\n",
        ] {
            assert_eq!(rejection(source).message, message);
        }
        accepts("try:\n pass\nexcept* Exception:\n pass\n");
    }

    #[test]
    fn except_forms_cannot_be_mixed() {
        let issue = rejection("try: pass\nexcept ValueError: pass\nexcept* TypeError: pass");
        assert_eq!(
            issue.message,
            "cannot have both 'except' and 'except*' on the same 'try'"
        );
        assert_eq!(issue.line, 3);
        assert_eq!(issue.offset, Some(1));
        assert_eq!(issue.end_offset, Some(8));
    }

    #[test]
    fn except_target_must_be_a_name() {
        let issue = rejection("try:\n pass\nexcept ValueError as obj.attr:\n pass\n");
        assert_eq!(issue.message, "cannot use except statement with attribute");
    }

    #[test]
    fn invalid_assignment_and_delete_targets() {
        assert!(rejection("foo() = 1")
            .message
            .starts_with("cannot assign to function call"));
        assert_eq!(rejection("del ...").message, "cannot delete ellipsis");
        assert_eq!(rejection("del f()").message, "cannot delete function call");
        assert_eq!(
            rejection("del __debug__").message,
            "cannot delete __debug__"
        );
        assert_eq!(rejection("None = 1").message, "cannot assign to None");
    }

    #[test]
    fn loop_control_outside_loop() {
        assert_eq!(rejection("break").message, "'break' outside loop");
        assert_eq!(
            rejection("class C:\n  if 0: continue").message,
            "'continue' not properly in loop"
        );
        assert_eq!(rejection("return 1").message, "'return' outside function");
    }

    #[test]
    fn import_star_is_module_only() {
        assert_eq!(
            rejection("def f():\n from sys import *\n").message,
            "import * only allowed at module level"
        );
        accepts("from sys import *\n");
    }

    #[test]
    fn declarations_are_checked() {
        assert_eq!(
            rejection("def f():\n print(x)\n global x\n").message,
            "name 'x' is used prior to global declaration"
        );
        assert_eq!(
            rejection("def f(x):\n global x\n").message,
            "name 'x' is parameter and global"
        );
        assert_eq!(
            rejection("def f(x):\n nonlocal x\n").message,
            "name 'x' is parameter and nonlocal"
        );
        assert_eq!(
            rejection("nonlocal x\n").message,
            "nonlocal declaration not allowed at module level"
        );
        assert_eq!(
            rejection("def f():\n nonlocal x\n").message,
            "no binding for nonlocal 'x' found"
        );
    }

    #[test]
    fn valid_source_still_compiles() {
        accepts("x = 1\ny = x + 2\n");
        accepts("for i in range(3):\n break\n");
        accepts("def f(a, *args, **kwargs):\n return a\n");
        accepts("with open('x') as handle:\n pass\n");
    }

    #[test]
    fn interactive_mode_enforces_a_single_statement() {
        let source = "a = 1; b = 2";
        let module = parse_checked(source, UnitMode::Single, "<test>", false)
            .expect("a semicolon statement list is one statement");
        assert!(single_mode_issue(&module, source, 0).is_none());

        let source = "a = 1\nb = 2";
        let module = parse_checked(source, UnitMode::Single, "<test>", false)
            .expect("two statements parse individually");
        let issue = single_mode_issue(&module, source, 0).expect("second line is rejected");
        assert_eq!(
            issue.message,
            "multiple statements found while compiling a single statement"
        );
    }

    #[test]
    fn interactive_mode_needs_an_implied_final_newline() {
        let source = "def f():\n    pass";
        let module = parse_checked(source, UnitMode::Single, "<test>", false)
            .expect("the compound statement parses");
        assert!(single_mode_issue(&module, source, 0).is_none());
        let issue = single_mode_issue(
            &module,
            source,
            PYCF_DONT_IMPLY_DEDENT | PYCF_ALLOW_INCOMPLETE_INPUT,
        )
        .expect("a compound statement at EOF is incomplete");
        assert!(issue.incomplete);

        let source = "def f():\n    pass\n";
        let module = parse_checked(source, UnitMode::Single, "<test>", false)
            .expect("the compound statement parses");
        assert!(single_mode_issue(&module, source, PYCF_DONT_IMPLY_DEDENT).is_none());
    }

    #[test]
    fn missing_colon_after_a_compound_header() {
        // test_syntax.test_barry_as_flufl_with_syntax_errors: the `!=` above
        // must not change the diagnostic for the `try` without its colon.
        let source = "def func1():\n    if a != b:\n        raise ValueError\n\ndef func2():\n    try\n        return 1\n    finally:\n        pass\n";
        let issue = rejection(source);
        assert_eq!(issue.message, "expected ':'");
        assert_eq!(issue.line, 6);
    }

    #[test]
    fn barry_swaps_the_inequality_operator() {
        let issue = parse_checked("2 != 3", UnitMode::Exec, "<test>", true)
            .expect_err("barry mode rejects !=");
        assert_eq!(
            issue.message,
            "with Barry as BDFL, use '<>' instead of '!='"
        );
        assert_eq!(issue.line, 1);
        assert_eq!(issue.offset, Some(3));
        assert_eq!(issue.end_offset, Some(5));

        parse_checked("2 <> 3", UnitMode::Exec, "<test>", true).expect("barry mode accepts <>");
        parse_checked(
            "from __future__ import barry_as_FLUFL\n2 <> 3",
            UnitMode::Exec,
            "<test>",
            false,
        )
        .expect("future import enables barry mode");

        let issue = rejection("2 <> 3");
        assert_eq!(
            issue.message,
            "invalid syntax. Maybe you meant '!=' instead of '<>'?"
        );
        assert_eq!(issue.offset, Some(3));
        assert_eq!(issue.end_offset, Some(5));
    }

    #[test]
    fn barry_ignores_operators_in_literals() {
        accepts("s = 'a != b <> c'\n");
        parse_checked(
            "from __future__ import barry_as_FLUFL\ns = 'a != b'\n",
            UnitMode::Exec,
            "<test>",
            false,
        )
        .expect("operator text inside a string is not a token");
    }

    #[test]
    fn blank_line_after_line_continuation() {
        accepts("\\\npass\n        \\\n\npass\n");
    }

    #[test]
    fn named_expression_target_messages() {
        let issue = rejection("((a, b) := (1, 2))");
        assert_eq!(
            issue.message,
            "cannot use assignment expressions with tuple"
        );
        let issue = rejection("(lambda: x := 1)");
        assert_eq!(
            issue.message,
            "cannot use assignment expressions with lambda"
        );
        let issue = rejection("[i := 0, j := 1 for i, j in [(1, 2)]]");
        assert_eq!(
            issue.message,
            "did you forget parentheses around the comprehension target?"
        );
    }

    #[test]
    fn named_expression_comprehension_rules() {
        // Rebind of an iteration variable.
        for source in [
            "[(i := 0) for i in range(5)]",
            "{i: (j := 0) for i in range(5) for j in range(5)}",
            "[[(j := 0) for i in range(5)] for j in range(5)]",
        ] {
            assert!(
                rejection(source).message.starts_with(
                    "assignment expression cannot rebind comprehension iteration variable"
                ),
                "{source}"
            );
        }
        // Inner loop declared after the assignment expression.
        assert_eq!(
            rejection("[i for i in range(5) if (j := 0) for j in range(5)]").message,
            "comprehension inner loop cannot rebind assignment expression target 'j'"
        );
        // Assignment expression in any iterable expression.
        assert_eq!(
            rejection("[i for i in [j for j in range(5) if (j := True)]]").message,
            "assignment expression cannot be used in a comprehension iterable expression"
        );
        // Class bodies cannot host it inside the comprehension.
        assert_eq!(
            rejection("class Foo:\n [(42, (((j := i)))) for i in range(5)]\n").message,
            "assignment expression within a comprehension cannot be used in a class body"
        );
        accepts("[(y := i) for i in range(5)]");
    }

    #[test]
    fn except_star_rejects_loop_control_even_in_loops() {
        let message = "'break', 'continue' and 'return' cannot appear in an except* block";
        for source in [
            "for i in range(5):\n try:\n  pass\n except* Exception:\n  if i: break\n",
            "for i in range(5):\n try:\n  pass\n except* Exception:\n  continue\n",
            "def f():\n for i in range(5):\n  try:\n   pass\n  except* Exception:\n   return 1\n",
        ] {
            assert_eq!(rejection(source).message, message);
        }
    }

    #[test]
    fn duplicate_function_arguments_are_rejected() {
        assert_eq!(
            rejection("def f(x, x):\n pass\n").message,
            "duplicate argument 'x' in function definition"
        );
        assert_eq!(
            rejection("g = lambda x, x: 1").message,
            "duplicate argument 'x' in function definition"
        );
    }

    #[test]
    fn future_imports_set_compiler_flags() {
        let module = parse_checked(
            "from __future__ import annotations\nx = 1\n",
            UnitMode::Exec,
            "<test>",
            false,
        )
        .expect("future import compiles");
        assert_eq!(module_future_flags(&module) & 0x0100_0000, 0x0100_0000);
        let module = parse_checked("x = 1\n", UnitMode::Exec, "<test>", false)
            .expect("plain source compiles");
        assert_eq!(module_future_flags(&module), 0);
    }

    #[test]
    fn invalid_escape_sequences_are_detected() {
        let chars: Vec<char> = r"'\e'".chars().collect();
        assert_eq!(first_invalid_escape(&chars, 1, 3), Some((1, 'e')));
        let chars: Vec<char> = r"'\n\\\x41'".chars().collect();
        assert_eq!(first_invalid_escape(&chars, 1, 9), None);
    }

    #[test]
    fn await_requires_an_async_scope() {
        assert_eq!(rejection("await x").message, "'await' outside function");
        assert_eq!(
            rejection("class C:\n await x").message,
            "'await' outside function"
        );
        assert_eq!(
            rejection("def f():\n await x").message,
            "'await' outside async function"
        );
        assert_eq!(
            rejection("lambda: await x").message,
            "'await' outside async function"
        );
        accepts("async def f():\n await x\n");
        assert_eq!(
            rejection("[await x for x in y]").message,
            "asynchronous comprehension outside of an asynchronous function"
        );
        assert_eq!(
            rejection("def f():\n [await x for x in y]").message,
            "asynchronous comprehension outside of an asynchronous function"
        );
        accepts("async def f():\n [await x for x in y]\n");
        accepts("(await x for x in y)");
        accepts("def f():\n (await x for x in y)\n");
        assert_eq!(
            rejection("(x for x in [await y for y in z])").message,
            "asynchronous comprehension outside of an asynchronous function"
        );
    }

    #[test]
    fn async_statements_require_an_async_scope() {
        assert_eq!(
            rejection("async for x in y:\n pass\n").message,
            "'async for' outside async function"
        );
        assert_eq!(
            rejection("async with x:\n pass\n").message,
            "'async with' outside async function"
        );
        assert_eq!(
            rejection("def f():\n async for x in y:\n  pass\n").message,
            "'async for' outside async function"
        );
        accepts("async def f():\n async for x in y:\n  pass\n");
        accepts("async def f():\n async with x:\n  pass\n");
    }

    #[test]
    fn generator_rules_inside_async_functions() {
        assert_eq!(
            rejection("async def f():\n yield from x\n").message,
            "'yield from' inside async function"
        );
        assert_eq!(
            rejection("async def f():\n yield 1\n return 2\n").message,
            "'return' with value in async generator"
        );
        accepts("async def f():\n yield 1\n return\n");
        accepts("async def f():\n return 2\n");
        assert_eq!(
            rejection("def f():\n [x for x in y if (yield x)]").message,
            "'yield' inside list comprehension"
        );
        accepts("def f():\n [x for x in (yield)]\n");
    }

    #[test]
    fn type_scopes_restrict_await() {
        assert_eq!(
            rejection("type T = await x").message,
            "await expression cannot be used within a type alias"
        );
        assert_eq!(
            rejection("type T = [await x for x in y]").message,
            "asynchronous comprehension outside of an asynchronous function"
        );
        assert_eq!(
            rejection("def f[T=await x](): pass\n").message,
            "await expression cannot be used within a TypeVar default"
        );
        assert_eq!(
            rejection("def f[T: await x](): pass\n").message,
            "await expression cannot be used within a TypeVar bound"
        );
        assert_eq!(
            rejection("def f[*Ts=await x](): pass\n").message,
            "await expression cannot be used within a TypeVarTuple default"
        );
        assert_eq!(
            rejection("def f[**P=await x](): pass\n").message,
            "await expression cannot be used within a ParamSpec default"
        );
        accepts("type T = (await x for x in y)");
        accepts("def f[T=(await x for x in y)](): pass\n");
    }

    #[test]
    fn type_parameters_validate_names_and_defaults() {
        assert_eq!(
            rejection("def f[T, T](): pass\n").message,
            "duplicate type parameter 'T'"
        );
        assert_eq!(
            rejection("class C[*A, **A]: pass\n").message,
            "duplicate type parameter 'A'"
        );
        assert_eq!(
            rejection("type X[**P, P] = int\n").message,
            "duplicate type parameter 'P'"
        );
        assert_eq!(
            rejection("def f[T=int, U](): pass\n").message,
            "non-default type parameter 'U' follows default type parameter"
        );
        assert_eq!(
            rejection("def f[*Ts=(), **P](): pass\n").message,
            "non-default type parameter 'P' follows default type parameter"
        );
        accepts("def f[T: int, U](): pass\n");
        accepts("def f[T=int, U=str](): pass\n");
        accepts("def f[T, U=int](): pass\n");
        accepts("def f[T=int, *Ts=(), **P=...](): pass\n");
    }

    #[test]
    fn syntax_warning_becomes_syntax_error_under_error_filter() {
        crate::exc::init();
        let action = value::str_alloc("error".to_string());
        let category = crate::exc::exception_class(crate::exc::SYNTAX_WARNING);
        let roots = crate::heap::root_values(&[action, category]);
        crate::modules::warnings::call("resetwarnings", &[]);
        crate::modules::warnings::call("simplefilter", &[action, category]);
        let issue = rejection("1 is 1");
        crate::modules::warnings::call("resetwarnings", &[]);
        crate::heap::release_roots(roots);
        assert_eq!(
            issue.message,
            "\"is\" with 'int' literal. Did you mean \"==\"?"
        );
    }

    #[test]
    fn top_level_await_flag_is_honored() {
        parse_checked_full("await x", UnitMode::Exec, "<test>", false, true)
            .expect("top-level await compiles with PyCF_ALLOW_TOP_LEVEL_AWAIT");
        parse_checked_full(
            "[await x for x in y]",
            UnitMode::Exec,
            "<test>",
            false,
            true,
        )
        .expect("top-level async comprehension compiles with the flag");
        let issue = parse_checked_full("class C:\n await x", UnitMode::Exec, "<test>", false, true)
            .expect_err("a class body is not an async scope");
        assert_eq!(issue.message, "'await' outside function");
    }

    #[test]
    fn bare_star_requires_keyword_only_parameters() {
        assert_eq!(
            rejection("def f(p1, *, **k1):\n pass\n").message,
            "named arguments must follow bare *"
        );
        assert_eq!(
            rejection("g = lambda *, **k: 1").message,
            "named arguments must follow bare *"
        );
        accepts("def f(**kwargs):\n pass\n");
        accepts("def f(p, *args, **kwargs):\n pass\n");
        accepts("def f(p, *, k=1, **kwargs):\n pass\n");
        accepts("def f(a: '*,', **kwargs):\n pass\n");
        accepts("def f(a: int * 2 = 1, **kwargs):\n pass\n");
    }
}

#[cfg(test)]
mod async_exec_tests {
    use super::*;

    /// Runs `source` in a fresh dict and returns that namespace.
    fn exec_source(source: &str) -> i64 {
        let source_value = value::str_alloc(source.to_string());
        let globals_ns = value::dict_new(Vec::new());
        let roots = crate::heap::root_values(&[source_value, globals_ns]);
        let _ = builtin_exec(&[source_value, globals_ns]);
        crate::heap::release_roots(roots);
        globals_ns
    }

    #[test]
    fn async_def_creates_a_drivable_coroutine() {
        // The heap is process-wide; the guard keeps a concurrently running
        // reset test from freeing these objects mid-test.
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let globals_ns = exec_source("async def f():\n    return 7\n");
        let roots = crate::heap::root_values(&[globals_ns]);
        assert!(!crate::exc::pending(), "exec(async def) failed");
        let function = dict_lookup(globals_ns, "f").expect("f is bound");
        let function_roots = crate::heap::root_values(std::slice::from_ref(&function));
        let flags = value::as_function(function).expect("function value").flags;
        assert_ne!(flags & value::FUNCTION_FLAG_ASYNC, 0);
        assert_eq!(flags & value::FUNCTION_FLAG_GENERATOR, 0);
        let coroutine = runtime_builtins::call(function, 0, std::ptr::null());
        assert!(
            !crate::exc::pending(),
            "calling the coroutine function failed"
        );
        let coroutine_roots = crate::heap::root_values(std::slice::from_ref(&coroutine));
        assert_eq!(
            value::as_fiber(coroutine).map(|fiber| fiber.kind),
            Some(fiber::FiberKind::Coroutine)
        );
        let result = fiber::await_value(coroutine);
        assert!(!crate::exc::pending(), "awaiting the coroutine failed");
        assert_eq!(value::as_integer(result), Some(7));
        crate::heap::release_roots(coroutine_roots);
        crate::heap::release_roots(function_roots);
        crate::heap::release_roots(roots);
    }

    /// The runtime compiler serves `globals()`/`locals()` from the namespace
    /// the caller supplied, not from a missing frame (test_builtin's
    /// `eval("globals()['A']", globals=data)`).
    #[test]
    fn namespaces_serve_direct_globals_and_locals() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let key = value::str_alloc("A".to_string());
        let item = int_value(7);
        let globals = value::dict_new(vec![(key, item)]);
        let roots = crate::heap::root_values(&[globals]);
        let source = value::str_alloc("globals()['A']".to_string());
        let source_roots = crate::heap::root_values(std::slice::from_ref(&source));
        let result = builtin_eval(&[source, globals]);
        assert!(!crate::exc::pending(), "eval(globals()...) failed");
        assert_eq!(value::as_integer(result), Some(7));

        let same = value::str_alloc("globals() is locals()".to_string());
        let same_roots = crate::heap::root_values(std::slice::from_ref(&same));
        let result = builtin_eval(&[same, globals]);
        assert_eq!(result, value::TRUE);

        let dir_source = value::str_alloc("dir()".to_string());
        let dir_roots = crate::heap::root_values(std::slice::from_ref(&dir_source));
        let result = builtin_eval(&[dir_source, globals]);
        let names: Vec<&str> = value::as_list(result)
            .unwrap_or(&[])
            .iter()
            .filter_map(|name| value::as_str(*name))
            .collect();
        assert!(names.contains(&"A"), "dir() names: {names:?}");
        crate::heap::release_roots(dir_roots);
        crate::heap::release_roots(same_roots);
        crate::heap::release_roots(source_roots);
        crate::heap::release_roots(roots);
    }

    /// A class body's `__class__`/`__classdict__` cells are visible to nested
    /// scopes, while the body itself still cannot read `__class__` before the
    /// class exists (test_listcomps' class-scope cases).
    #[test]
    fn class_body_cells_are_visible_to_nested_scopes() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let globals = exec_source(
            "class C:\n    f = lambda: __class__\n    d = [(lambda: __classdict__)() for _ in [1]][0]\n",
        );
        let roots = crate::heap::root_values(&[globals]);
        assert!(!crate::exc::pending(), "class body failed");
        let class = dict_lookup(globals, "C").expect("C is bound");
        let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
        let namespace = value::class_namespace(class);
        let function = namespace
            .iter()
            .find(|(name, _)| name == "f")
            .map(|(_, item)| *item)
            .expect("f is a class attribute");
        let function_roots = crate::heap::root_values(std::slice::from_ref(&function));
        let class_value = runtime_builtins::call(function, 0, std::ptr::null());
        assert!(!crate::exc::pending(), "lexical __class__ lookup failed");
        assert_eq!(class_value, class);
        let dict = namespace
            .iter()
            .find(|(name, _)| name == "d")
            .map(|(_, item)| *item)
            .expect("d is a class attribute");
        let dict_roots = crate::heap::root_values(std::slice::from_ref(&dict));
        assert!(
            value::as_dict(dict)
                .unwrap_or(&[])
                .iter()
                .any(|(key, _)| value::as_str(*key) == Some("f")),
            "__classdict__ is the class body namespace"
        );

        let failed = exec_source("class D:\n    value = __class__\n");
        assert_eq!(crate::exc::pending_tag(), ExcKind::NameError.tag() as i64);
        crate::exc::clear();
        crate::heap::release_roots(crate::heap::root_values(&[failed]));
        crate::heap::release_roots(dict_roots);
        crate::heap::release_roots(function_roots);
        crate::heap::release_roots(class_roots);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn async_generator_yields_items() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let globals_ns = exec_source("async def g():\n    yield 1\n    yield 2\n");
        let roots = crate::heap::root_values(&[globals_ns]);
        assert!(!crate::exc::pending(), "exec(async gen) failed");
        let function = dict_lookup(globals_ns, "g").expect("g is bound");
        let function_roots = crate::heap::root_values(std::slice::from_ref(&function));
        let flags = value::as_function(function).expect("function value").flags;
        assert_ne!(flags & value::FUNCTION_FLAG_ASYNC, 0);
        assert_ne!(flags & value::FUNCTION_FLAG_GENERATOR, 0);
        let agen = runtime_builtins::call(function, 0, std::ptr::null());
        assert!(!crate::exc::pending(), "calling the async generator failed");
        let agen_roots = crate::heap::root_values(std::slice::from_ref(&agen));
        assert_eq!(
            value::as_fiber(agen).map(|fiber| fiber.kind),
            Some(fiber::FiberKind::AsyncGenerator)
        );
        let mut items = Vec::new();
        loop {
            let awaitable = methods::call(
                agen,
                b"__anext__".as_ptr(),
                "__anext__".len(),
                0,
                std::ptr::null(),
            );
            let item = fiber::await_value(awaitable);
            if crate::exc::pending() {
                assert_eq!(
                    crate::exc::pending_tag(),
                    ExcKind::StopAsyncIteration.tag() as i64
                );
                crate::exc::clear();
                break;
            }
            items.push(value::as_integer(item).expect("integer item"));
        }
        assert_eq!(items, vec![1, 2]);
        crate::heap::release_roots(agen_roots);
        crate::heap::release_roots(function_roots);
        crate::heap::release_roots(roots);
    }

    fn list_ints(item: i64) -> Vec<i64> {
        value::as_list(item)
            .unwrap_or(&[])
            .iter()
            .filter_map(|entry| value::as_integer(*entry))
            .collect()
    }

    #[test]
    fn comprehensions_expose_their_iteration_variable() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let globals_ns = exec_source(
            "items = [locals()['x'] for x in [1, 2]]\n\
             items2 = [vars()['x'] for x in [1, 2]]\n\
             items3 = [('x' in dir()) for x in [1, 2]]\n\
             items4 = [eval('x') for x in [1, 2]]\n",
        );
        assert!(!crate::exc::pending(), "comprehension locals failed");
        let roots = crate::heap::root_values(&[globals_ns]);
        for name in ["items", "items2", "items4"] {
            let item = dict_lookup(globals_ns, name).expect("binding");
            assert_eq!(list_ints(item), vec![1, 2], "{name}");
        }
        let dir_items = dict_lookup(globals_ns, "items3").expect("items3");
        assert_eq!(
            value::as_list(dir_items)
                .unwrap_or(&[])
                .iter()
                .map(|item| value::truthy(*item))
                .collect::<Vec<_>>(),
            vec![true, true]
        );
        crate::heap::release_roots(roots);
    }

    #[test]
    fn class_bodies_record_annotations() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let globals_ns = exec_source("class A:\n    x: int\n    y: str = 'a'\n");
        assert!(!crate::exc::pending(), "annotated class failed");
        let roots = crate::heap::root_values(&[globals_ns]);
        let class = dict_lookup(globals_ns, "A").expect("A is bound");
        let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
        let annotations = value::class_annotations(class).expect("annotations mapping");
        let names: Vec<&str> = value::as_dict(annotations)
            .unwrap_or(&[])
            .iter()
            .filter_map(|(key, _)| value::as_str(*key))
            .collect();
        assert_eq!(names, vec!["x", "y"]);
        // Annotation-only names are not bound in the class body.
        assert!(value::class_own_lookup(class, "x").is_none());
        crate::heap::release_roots(class_roots);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn genexp_walrus_binds_in_the_enclosing_scope() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let globals_ns = exec_source(
            "gen = (c := i for i in [1, 2])\n\
             values = list(gen)\n",
        );
        assert!(!crate::exc::pending(), "genexp walrus failed");
        let roots = crate::heap::root_values(&[globals_ns]);
        let values = dict_lookup(globals_ns, "values").expect("values");
        assert_eq!(list_ints(values), vec![1, 2]);
        let bound = dict_lookup(globals_ns, "c").expect("walrus binds in enclosing scope");
        assert_eq!(value::as_integer(bound), Some(2));
        crate::heap::release_roots(roots);
    }

    #[test]
    fn exec_handlers_expose_the_active_exception() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let globals_ns = exec_source(
            "caught = None\ntry:\n    1 / 0\nexcept Exception as error:\n    import sys\n    caught = sys.exc_info()[1] is error\nfinally:\n    pass\n",
        );
        assert!(!crate::exc::pending(), "exec(try/except) failed");
        let roots = crate::heap::root_values(&[globals_ns]);
        assert_eq!(dict_lookup(globals_ns, "caught"), Some(value::TRUE));
        crate::heap::release_roots(roots);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{encode_int, NONE};

    thread_local! {
        /// Values the test's `sys.displayhook` observed, in call order.
        static DISPLAYED: std::cell::RefCell<Vec<i64>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    extern "C" fn record_display(args: *const i64) -> i64 {
        // SAFETY: called with `(value,)` for a one-argument hook.
        let values = unsafe { std::slice::from_raw_parts(args, 1) };
        DISPLAYED.with(|seen| seen.borrow_mut().push(values[0]));
        NONE
    }

    fn string(text: &str) -> i64 {
        value::str_from_bytes(text.as_bytes())
    }

    fn take_displayed() -> Vec<i64> {
        DISPLAYED.with(|seen| std::mem::take(&mut *seen.borrow_mut()))
    }

    fn pending_message() -> String {
        value::to_string(exc::pending_value())
    }

    /// Compiles `source` exactly like doctest does (`compile(..., 'single')`)
    /// and runs the code object against `namespace`.
    fn exec_single(source: &str, namespace: i64) {
        let code = builtin_compile(&[string(source), string("<doctest>"), string("single")]);
        assert!(!exc::pending(), "{}", pending_message());
        let _ = builtin_exec(&[code, namespace]);
        assert!(!exc::pending(), "{}", pending_message());
    }

    #[test]
    fn single_mode_examples_share_a_namespace_and_use_sys_displayhook() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        take_displayed();
        let hook = value::function_new(
            record_display as *const () as usize,
            1,
            "displayhook".to_string(),
        );
        globals::set_attribute_override("sys", "displayhook", hook);

        // Doctest compiles every example separately and passes the same globs
        // dict, so a later example must observe an earlier assignment.
        let namespace = value::dict_new(Vec::new());
        exec_single("a = 5\n", namespace);
        exec_single("a\n", namespace);
        // PRINT_EXPR runs for every expression statement, `None` included,
        // and for expression statements nested in a compound statement.
        exec_single("None\n", namespace);
        exec_single("for i in range(2):\n    i\n", namespace);

        let displayed = take_displayed();
        assert_eq!(
            displayed,
            vec![
                encode_int(5).unwrap(),
                NONE,
                encode_int(0).unwrap(),
                encode_int(1).unwrap()
            ]
        );

        globals::remove_attribute_override("sys", "displayhook");
        assert!(!exc::pending());
    }
}
