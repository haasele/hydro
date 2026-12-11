#![allow(clippy::while_let_loop, clippy::explicit_auto_deref)]
#![allow(non_snake_case)]
//! `ast`: the runtime AST surface and `literal_eval`.
//!
//! `ast.literal_eval` is the original Hydro subset used by `rich.markup`. The
//! module also implements the runtime surface `annotationlib` needs:
//!
//! * `parse(source, filename='<unknown>', mode='exec', *, type_comments=False,
//!   feature_version=None)` and `unparse(node)`;
//! * the expression node constructors (`ast.Name`, `ast.Constant`,
//!   `ast.Attribute`, `ast.Subscript`, `ast.Call`, `ast.Tuple`, `ast.List`,
//!   `ast.Set`, `ast.Dict`, `ast.Slice`, `ast.Starred`, `ast.BinOp`,
//!   `ast.UnaryOp`, `ast.BoolOp`, `ast.Compare`, `ast.keyword`,
//!   `ast.Expression`, `ast.Module`, `ast.Expr`);
//! * the statement and helper node constructors (`ast.Assign`, `ast.Return`,
//!   `ast.If`, `ast.FunctionDef`, `ast.ClassDef`, `ast.Try`, `ast.TryStar`,
//!   `ast.Match`, the `ast.Match*` pattern nodes, `ast.ListComp`,
//!   `ast.arguments`, `ast.alias`, `ast.withitem`, `ast.TypeAlias`,
//!   `ast.TypeVar`, ...). Construction accepts positional or keyword fields,
//!   gives sequence fields a fresh empty list and unknown keywords a
//!   `TypeError`, like CPython; `_fields` lists the CPython field order;
//! * the operator/context node classes (`ast.Add`, `ast.Eq`, `ast.Load`, ...)
//!   and the `ast.AST`/`ast.NodeVisitor`/`ast.NodeTransformer` classes.
//! * the PEP 750 template nodes `ast.TemplateStr(values=...)` and
//!   `ast.Interpolation(value, str, conversion, format_spec)`, which `unparse`
//!   renders back as a `t'...'` literal (the shape `annotationlib` produces).
//!
//! The node classes are native class values, so `isinstance(node, ast.AST)`
//! and `class _Fixer(ast.NodeTransformer)` behave like CPython. Construction
//! goes through the module call path (`ast.Name(id=...)`), which accepts the
//! CPython field names positionally or by keyword.
//!
//! Documented limits:
//!
//! * The runtime has no Python compiler/parser dependency, so `parse`
//!   implements the expression grammar used by annotation strings (names,
//!   attributes, subscripts, calls, literals, containers, slices, unary and
<<<<<<< HEAD
//!   binary/boolean/comparison operators) plus the statement forms the AST
//!   surface exposes: `def`/`async def` (decorators, annotated and defaulted
//!   parameters, `*args`/`**kwargs`, keyword-only parameters, return
//!   annotations, PEP 695 type parameters), `class` (bases, class keywords,
//!   star-unpacking, decorators, type parameters), imports, assignments,
//!   `if`/`for`/`while`/`with`/`try` (including `except*` and their `else`
//!   clauses), `raise`, `assert`, `global`/`nonlocal`, `break`/`continue`,
//!   `del`, `pass`, lambdas, conditional expressions, `yield`/`yield from`,
//!   `await`, `:=`, and expression statements with indented suites. String
//!   literals accept the `r`/`u`/`b` prefixes and adjacent-literal
//!   concatenation; `f`/`t` strings parse replacement fields (nested quotes,
//!   conversions, format specs and `=` debug text), and invalid escape
//!   sequences raise CPython's `SyntaxWarning`. Other statements raise a
//!   tagged `NotImplementedError` instead of returning a fabricated tree.
//! * `type_comments=True` collects `# type:` comments into the statement
//!   `type_comment` fields and `# type: ignore` entries into
//!   `Module.type_ignores`; `feature_version` is validated and otherwise
//!   ignored because the runtime grammar has no version gates.
//! * `unparse` reconstructs CPython's canonical text for the supported
//!   expression and statement nodes (including docstrings, f/t-strings,
//!   imports, assignments, control flow and PEP 695 type parameters).
//!   Invalid nodes raise `ValueError`, like CPython's unparser.
=======
//!   binary/boolean/comparison operators), the simple statement forms
//!   (`Assign`, `AugAssign`, expression statements), the compound statements
//!   used by tooling (`def`/`async def`, `for`/`async for`, `with`/`async
//!   with`, `while`, `try`), and `pass`/`return`/`break`/`continue`.
//!   `mode="func_type"` returns a `FunctionType`. Statements outside that
//!   subset raise a tagged `NotImplementedError` instead of returning a
//!   fabricated empty tree.
//! * `type_comments=True` records the type comment of `def`/`async def`,
//!   `for`, `with` and `Assign` nodes, the per-parameter `type_comment` of
//!   `ast.arg`, and `# type: ignore` comments in `Module.type_ignores`.
//!   Comments in other positions raise `SyntaxError`, matching CPython.
//! * `feature_version` gates the grammar features the subset implements:
//!   `async`/`await` (3.5), `@` (3.5), async comprehensions and numeric
//!   underscores (3.6), and positional-only parameters (3.8).
//! * `unparse` reconstructs the canonical expression text; a parsed
//!   `Module`/`Expression` remembers its source and returns it verbatim.
//!   Unsupported node kinds raise a tagged `NotImplementedError`, never a fake
//!   empty string.
>>>>>>> main

use super::ModuleDef;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use hydro_ir::ParamKind;
use num_bigint::BigInt;

use crate::container;
use crate::exc::{self, NOT_IMPLEMENTED_ERROR, SYNTAX_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use crate::methods;
use crate::ops;
use crate::value::{self, FALSE, NONE, TRUE};

/// Maximum container nesting accepted by [`parse_literal`]/[`LiteralParser`].
const MAX_LITERAL_DEPTH: usize = 64;

/// One constructible AST node: its Python class name, base class name and
/// CPython field order.
struct NodeSpec {
    name: &'static str,
    base: &'static str,
    fields: &'static [&'static str],
    /// Native `__init__` trampoline used when the class value is called
    /// dynamically (`ast.List(elts)` inside `_Stringifier`).
    init: extern "C" fn(*const i64) -> i64,
}

const NODE_SPECS: &[NodeSpec] = &[
    NodeSpec {
        name: "Module",
        base: "mod",
        fields: &["body", "type_ignores"],
        init: init_Module,
    },
    NodeSpec {
        name: "Expression",
        base: "mod",
        fields: &["body"],
        init: init_Expression,
    },
    NodeSpec {
<<<<<<< HEAD
        name: "Interactive",
        base: "mod",
        fields: &["body"],
        init: init_Interactive,
    },
    NodeSpec {
=======
>>>>>>> main
        name: "FunctionType",
        base: "mod",
        fields: &["argtypes", "returns"],
        init: init_FunctionType,
    },
    NodeSpec {
        name: "Expr",
        base: "stmt",
        fields: &["value"],
        init: init_Expr,
    },
    NodeSpec {
        name: "Name",
        base: "expr",
        fields: &["id", "ctx"],
        init: init_Name,
    },
    NodeSpec {
        name: "Constant",
        base: "expr",
        fields: &["value", "kind"],
        init: init_Constant,
    },
    NodeSpec {
        name: "Attribute",
        base: "expr",
        fields: &["value", "attr", "ctx"],
        init: init_Attribute,
    },
    NodeSpec {
        name: "Subscript",
        base: "expr",
        fields: &["value", "slice", "ctx"],
        init: init_Subscript,
    },
    NodeSpec {
        name: "Call",
        base: "expr",
        fields: &["func", "args", "keywords"],
        init: init_Call,
    },
    NodeSpec {
        name: "keyword",
        base: "AST",
        fields: &["arg", "value"],
        init: init_keyword,
    },
    // `ast.arg(arg, annotation, type_comment)`: `inspect.parse_name` builds
    // this node for a name it cannot match against the parameters.
    NodeSpec {
        name: "arg",
        base: "AST",
        fields: &["arg", "annotation", "type_comment"],
        init: init_arg,
    },
    NodeSpec {
        name: "Tuple",
        base: "expr",
        fields: &["elts", "ctx"],
        init: init_Tuple,
    },
    NodeSpec {
        name: "List",
        base: "expr",
        fields: &["elts", "ctx"],
        init: init_List,
    },
    NodeSpec {
        name: "Set",
        base: "expr",
        fields: &["elts"],
        init: init_Set,
    },
    NodeSpec {
        name: "Dict",
        base: "expr",
        fields: &["keys", "values"],
        init: init_Dict,
    },
    NodeSpec {
        name: "Slice",
        base: "expr",
        fields: &["lower", "upper", "step"],
        init: init_Slice,
    },
    NodeSpec {
        name: "Starred",
        base: "expr",
        fields: &["value", "ctx"],
        init: init_Starred,
    },
    NodeSpec {
        name: "BinOp",
        base: "expr",
        fields: &["left", "op", "right"],
        init: init_BinOp,
    },
    NodeSpec {
        name: "UnaryOp",
        base: "expr",
        fields: &["op", "operand"],
        init: init_UnaryOp,
    },
    NodeSpec {
        name: "BoolOp",
        base: "expr",
        fields: &["op", "values"],
        init: init_BoolOp,
    },
    NodeSpec {
        name: "Compare",
        base: "expr",
        fields: &["left", "ops", "comparators"],
        init: init_Compare,
    },
    NodeSpec {
        name: "IfExp",
        base: "expr",
        fields: &["test", "body", "orelse"],
        init: init_IfExp,
    },
    // PEP 750 template-string nodes. `annotationlib` builds these from a
    // `Template` value in `_template_to_ast_literal`; `unparse` renders them
    // back as a `t'...'` literal.
    NodeSpec {
        name: "Interpolation",
        base: "expr",
        fields: &["value", "str", "conversion", "format_spec"],
        init: init_Interpolation,
    },
    NodeSpec {
        name: "TemplateStr",
        base: "expr",
        fields: &["values"],
        init: init_TemplateStr,
    },
    // Statement and helper nodes. `doctest`, `logging`, `hashlib`, `pdb` and
    // `venv` inspect or build these from the runtime AST surface, so they are
    // real classes with the CPython field order, not opaque placeholders.
    NodeSpec {
        name: "Return",
        base: "stmt",
        fields: &["value"],
        init: init_Return,
    },
    NodeSpec {
        name: "If",
        base: "stmt",
        fields: &["test", "body", "orelse"],
        init: init_If,
    },
    NodeSpec {
        name: "Else",
        base: "stmt",
        fields: &["body"],
        init: init_Else,
    },
    NodeSpec {
        name: "For",
        base: "stmt",
        fields: &["target", "iter", "body", "orelse", "type_comment"],
        init: init_For,
    },
    NodeSpec {
        name: "While",
        base: "stmt",
        fields: &["test", "body", "orelse"],
        init: init_While,
    },
    NodeSpec {
        name: "Try",
        base: "stmt",
        fields: &["body", "handlers", "orelse", "finalbody"],
        init: init_Try,
    },
    NodeSpec {
        name: "ExceptHandler",
        base: "excepthandler",
        fields: &["type", "name", "body"],
        init: init_ExceptHandler,
    },
    NodeSpec {
        name: "Raise",
        base: "stmt",
        fields: &["exc", "cause"],
        init: init_Raise,
    },
    NodeSpec {
        name: "Assert",
        base: "stmt",
        fields: &["test", "msg"],
        init: init_Assert,
    },
    NodeSpec {
        name: "Import",
        base: "stmt",
        fields: &["names"],
        init: init_Import,
    },
    NodeSpec {
        name: "ImportFrom",
        base: "stmt",
        fields: &["module", "names", "level"],
        init: init_ImportFrom,
    },
    NodeSpec {
        name: "FunctionDef",
        base: "stmt",
        fields: &[
            "name",
            "args",
            "body",
            "decorator_list",
            "returns",
            "type_comment",
            "type_params",
        ],
        init: init_FunctionDef,
    },
    NodeSpec {
        name: "AsyncFunctionDef",
        base: "stmt",
        fields: &[
            "name",
            "args",
            "body",
            "decorator_list",
            "returns",
            "type_comment",
            "type_params",
        ],
        init: init_AsyncFunctionDef,
    },
    NodeSpec {
        name: "ClassDef",
        base: "stmt",
        fields: &[
            "name",
            "bases",
            "keywords",
            "body",
            "decorator_list",
            "type_params",
        ],
        init: init_ClassDef,
    },
    NodeSpec {
        name: "With",
        base: "stmt",
        fields: &["items", "body", "type_comment"],
        init: init_With,
    },
    NodeSpec {
        name: "AsyncWith",
        base: "stmt",
        fields: &["items", "body", "type_comment"],
        init: init_AsyncWith,
    },
    NodeSpec {
        name: "Match",
        base: "stmt",
        fields: &["subject", "cases"],
        init: init_Match,
    },
    // CPython spells this one lowercase (`ast.match_case`); `MatchCase` is
    // accepted as an alias below.
    NodeSpec {
        name: "match_case",
        base: "AST",
        fields: &["pattern", "guard", "body"],
        init: init_match_case,
    },
    NodeSpec {
        name: "AugAssign",
        base: "stmt",
        fields: &["target", "op", "value"],
        init: init_AugAssign,
    },
    NodeSpec {
        name: "AnnAssign",
        base: "stmt",
        fields: &["target", "annotation", "value", "simple"],
        init: init_AnnAssign,
    },
    NodeSpec {
        name: "Delete",
        base: "stmt",
        fields: &["targets"],
        init: init_Delete,
    },
    NodeSpec {
        name: "Global",
        base: "stmt",
        fields: &["names"],
        init: init_Global,
    },
    NodeSpec {
        name: "Nonlocal",
        base: "stmt",
        fields: &["names"],
        init: init_Nonlocal,
    },
    NodeSpec {
        name: "Pass",
        base: "stmt",
        fields: &[],
        init: init_Pass,
    },
    NodeSpec {
        name: "Break",
        base: "stmt",
        fields: &[],
        init: init_Break,
    },
    NodeSpec {
        name: "Continue",
        base: "stmt",
        fields: &[],
        init: init_Continue,
    },
    NodeSpec {
        name: "Yield",
        base: "expr",
        fields: &["value"],
        init: init_Yield,
    },
    NodeSpec {
        name: "YieldFrom",
        base: "expr",
        fields: &["value"],
        init: init_YieldFrom,
    },
    NodeSpec {
        name: "Await",
        base: "expr",
        fields: &["value"],
        init: init_Await,
    },
    NodeSpec {
        name: "Lambda",
        base: "expr",
        fields: &["args", "body"],
        init: init_Lambda,
    },
    NodeSpec {
        name: "JoinedStr",
        base: "expr",
        fields: &["values"],
        init: init_JoinedStr,
    },
    NodeSpec {
        name: "FormattedValue",
        base: "expr",
        fields: &["value", "conversion", "format_spec"],
        init: init_FormattedValue,
    },
    NodeSpec {
        name: "comprehension",
        base: "AST",
        fields: &["target", "iter", "ifs", "is_async"],
        init: init_comprehension,
    },
    NodeSpec {
        name: "arguments",
        base: "AST",
        fields: &[
            "posonlyargs",
            "args",
            "vararg",
            "kwonlyargs",
            "kw_defaults",
            "kwarg",
            "defaults",
        ],
        init: init_arguments,
    },
    NodeSpec {
        name: "alias",
        base: "AST",
        fields: &["name", "asname"],
        init: init_alias,
    },
    NodeSpec {
        name: "withitem",
        base: "AST",
        fields: &["context_expr", "optional_vars"],
        init: init_withitem,
    },
    NodeSpec {
        name: "TypeAlias",
        base: "stmt",
        fields: &["name", "type_params", "value"],
        init: init_TypeAlias,
    },
    NodeSpec {
        name: "TypeVar",
        base: "type_param",
        fields: &["name", "bound", "default_value"],
        init: init_TypeVar,
    },
    NodeSpec {
        name: "ParamSpec",
        base: "type_param",
        fields: &["name", "default_value"],
        init: init_ParamSpec,
    },
    NodeSpec {
        name: "TypeVarTuple",
        base: "type_param",
        fields: &["name", "default_value"],
        init: init_TypeVarTuple,
    },
    NodeSpec {
        name: "Assign",
        base: "stmt",
        fields: &["targets", "value", "type_comment"],
        init: init_Assign,
    },
    NodeSpec {
        name: "NamedExpr",
        base: "expr",
        fields: &["target", "value"],
        init: init_NamedExpr,
    },
    NodeSpec {
        name: "TypeIgnore",
        base: "type_ignore",
        fields: &["lineno", "tag"],
        init: init_TypeIgnore,
    },
    NodeSpec {
        name: "TryStar",
        base: "stmt",
        fields: &["body", "handlers", "orelse", "finalbody"],
        init: init_TryStar,
    },
    NodeSpec {
        name: "AsyncFor",
        base: "stmt",
        fields: &["target", "iter", "body", "orelse", "type_comment"],
        init: init_AsyncFor,
    },
    // Structural pattern-matching pattern nodes (`match` statements).
    NodeSpec {
        name: "MatchValue",
        base: "pattern",
        fields: &["value"],
        init: init_MatchValue,
    },
    NodeSpec {
        name: "MatchSingleton",
        base: "pattern",
        fields: &["value"],
        init: init_MatchSingleton,
    },
    NodeSpec {
        name: "MatchSequence",
        base: "pattern",
        fields: &["patterns"],
        init: init_MatchSequence,
    },
    NodeSpec {
        name: "MatchMapping",
        base: "pattern",
        fields: &["keys", "patterns", "rest"],
        init: init_MatchMapping,
    },
    NodeSpec {
        name: "MatchClass",
        base: "pattern",
        fields: &["cls", "patterns", "kwd_attrs", "kwd_patterns"],
        init: init_MatchClass,
    },
    NodeSpec {
        name: "MatchStar",
        base: "pattern",
        fields: &["name"],
        init: init_MatchStar,
    },
    NodeSpec {
        name: "MatchAs",
        base: "pattern",
        fields: &["pattern", "name"],
        init: init_MatchAs,
    },
    NodeSpec {
        name: "MatchOr",
        base: "pattern",
        fields: &["patterns"],
        init: init_MatchOr,
    },
    // Comprehension expressions (`comp` nodes).
    NodeSpec {
        name: "ListComp",
        base: "expr",
        fields: &["elt", "generators"],
        init: init_ListComp,
    },
    NodeSpec {
        name: "SetComp",
        base: "expr",
        fields: &["elt", "generators"],
        init: init_SetComp,
    },
    NodeSpec {
        name: "DictComp",
        base: "expr",
        fields: &["key", "value", "generators"],
        init: init_DictComp,
    },
    NodeSpec {
        name: "GeneratorExp",
        base: "expr",
        fields: &["elt", "generators"],
        init: init_GeneratorExp,
    },
];

/// Sequence fields whose omitted default is a fresh empty list, matching the
/// CPython constructors. Earlier expression node specs keep their historical
/// all-`None` defaults, so their construction is unchanged.
const NODE_LIST_FIELDS: &[(&str, &[&str])] = &[
    ("Interactive", &["body"]),
    ("FunctionType", &["argtypes"]),
    ("If", &["body", "orelse"]),
    ("Else", &["body"]),
    ("For", &["body", "orelse"]),
    ("While", &["body", "orelse"]),
    ("Try", &["body", "handlers", "orelse", "finalbody"]),
    ("ExceptHandler", &["body"]),
    ("Import", &["names"]),
    ("ImportFrom", &["names"]),
    ("FunctionDef", &["body", "decorator_list", "type_params"]),
    (
        "AsyncFunctionDef",
        &["body", "decorator_list", "type_params"],
    ),
    (
        "ClassDef",
        &["bases", "keywords", "body", "decorator_list", "type_params"],
    ),
    ("With", &["items", "body"]),
    ("AsyncWith", &["items", "body"]),
    ("Match", &["cases"]),
    ("match_case", &["body"]),
    ("Delete", &["targets"]),
    ("Global", &["names"]),
    ("Nonlocal", &["names"]),
    ("JoinedStr", &["values"]),
    ("comprehension", &["ifs"]),
    (
        "arguments",
        &[
            "posonlyargs",
            "args",
            "kwonlyargs",
            "kw_defaults",
            "defaults",
        ],
    ),
    ("TypeAlias", &["type_params"]),
    ("Assign", &["targets"]),
    ("TryStar", &["body", "handlers", "orelse", "finalbody"]),
    ("AsyncFor", &["body", "orelse"]),
    ("MatchSequence", &["patterns"]),
    ("MatchMapping", &["keys", "patterns"]),
    ("MatchClass", &["patterns", "kwd_attrs", "kwd_patterns"]),
    ("MatchOr", &["patterns"]),
    ("ListComp", &["generators"]),
    ("SetComp", &["generators"]),
    ("DictComp", &["generators"]),
    ("GeneratorExp", &["generators"]),
];

/// Names that resolve to an existing node spec. CPython spells the helper
/// nodes lowercase; the capitalized spellings are accepted because the
/// runtime AST surface historically documented them that way.
const NODE_ALIASES: &[(&str, &str)] = &[
    ("MatchCase", "match_case"),
    ("Comprehension", "comprehension"),
];

fn list_fields_for(name: &str) -> &'static [&'static str] {
    NODE_LIST_FIELDS
        .iter()
        .find(|(node, _)| *node == name)
        .map(|(_, fields)| *fields)
        .unwrap_or(&[])
}

fn node_spec(name: &str) -> Option<&'static NodeSpec> {
    if let Some(spec) = NODE_SPECS.iter().find(|spec| spec.name == name) {
        return Some(spec);
    }
    let canonical = NODE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map(|(_, canonical)| *canonical)?;
    NODE_SPECS.iter().find(|spec| spec.name == canonical)
}

/// The unique value the class-call signature uses for an omitted sequence
/// field, so the trampoline can allocate a fresh list without confusing an
/// explicit `None` with an omitted argument.
fn sequence_default_marker() -> i64 {
    ensure_registry();
    let guard = registry_lock();
    match guard.as_ref() {
        // The value is permanently rooted by `build_registry`.
        Some(registry) => registry.sequence_default,
        None => NONE,
    }
}

/// Replaces the omission marker of a declared sequence field with a fresh
/// empty list; every other value is stored unchanged.
fn node_field_value(item: i64, field: &str, list_fields: &[&str]) -> i64 {
    if list_fields.contains(&field) && item == sequence_default_marker() {
        return value::list_new(Vec::new());
    }
    item
}

/// Defines one `__init__` trampoline that stores the declared fields on the
/// instance the class-call path allocated.
///
/// Unknown keywords raise `TypeError` like CPython instead of inventing an
/// attribute, and omitted sequence fields receive a new empty list.
macro_rules! node_init {
    ($function:ident, [$($field:literal),* $(,)?]) => {
        // Fieldless nodes (`Pass`, `Break`, `Continue`) expand to no field
        // reads, so `list_fields` and the `mut` on `index` are unused there.
        #[allow(unused_variables, unused_mut)]
        extern "C" fn $function(argv: *const i64) -> i64 {
            // SAFETY: the class-call binder passes one slot per declared
            // parameter (self, the fields in order, then `**kwargs`).
            let instance = unsafe { *argv };
            let class_name = value::instance_class_value(instance)
                .and_then(value::class_display_name)
                .unwrap_or("AST");
            let list_fields = list_fields_for(class_name);
            let mut index = 1usize;
            $(
                let item = node_field_value(unsafe { *argv.add(index) }, $field, list_fields);
                value::instance_setattr(instance, $field.to_string(), item);
                index += 1;
            )*
            let keywords = unsafe { *argv.add(index) };
            if let Some(entries) = value::as_dict(keywords) {
                for (key, item) in entries {
                    let Some(name) = value::as_str(*key) else { continue };
                    if ![$($field),*].contains(&name) {
                        return type_error(&format!(
                            "{class_name}.__init__() got an unexpected keyword argument '{name}'"
                        ));
                    }
                    value::instance_setattr(instance, name.to_string(), *item);
                }
            }
            NONE
        }
    };
}

node_init!(init_Module, ["body", "type_ignores"]);
node_init!(init_Expression, ["body"]);
<<<<<<< HEAD
node_init!(init_Interactive, ["body"]);
=======
>>>>>>> main
node_init!(init_FunctionType, ["argtypes", "returns"]);
node_init!(init_Expr, ["value"]);
node_init!(init_Name, ["id", "ctx"]);
node_init!(init_Constant, ["value", "kind"]);
node_init!(init_Attribute, ["value", "attr", "ctx"]);
node_init!(init_Subscript, ["value", "slice", "ctx"]);
node_init!(init_Call, ["func", "args", "keywords"]);
node_init!(init_keyword, ["arg", "value"]);
node_init!(init_arg, ["arg", "annotation", "type_comment"]);
node_init!(init_Tuple, ["elts", "ctx"]);
node_init!(init_List, ["elts", "ctx"]);
node_init!(init_Set, ["elts"]);
node_init!(init_Dict, ["keys", "values"]);
node_init!(init_Slice, ["lower", "upper", "step"]);
node_init!(init_Starred, ["value", "ctx"]);
node_init!(init_BinOp, ["left", "op", "right"]);
node_init!(init_UnaryOp, ["op", "operand"]);
node_init!(init_BoolOp, ["op", "values"]);
node_init!(init_Compare, ["left", "ops", "comparators"]);
node_init!(init_IfExp, ["test", "body", "orelse"]);
node_init!(
    init_Interpolation,
    ["value", "str", "conversion", "format_spec"]
);
node_init!(init_TemplateStr, ["values"]);
node_init!(init_Return, ["value"]);
node_init!(init_If, ["test", "body", "orelse"]);
node_init!(init_Else, ["body"]);
node_init!(
    init_For,
    ["target", "iter", "body", "orelse", "type_comment"]
);
node_init!(init_While, ["test", "body", "orelse"]);
node_init!(init_Try, ["body", "handlers", "orelse", "finalbody"]);
node_init!(init_ExceptHandler, ["type", "name", "body"]);
node_init!(init_Raise, ["exc", "cause"]);
node_init!(init_Assert, ["test", "msg"]);
node_init!(init_Import, ["names"]);
node_init!(init_ImportFrom, ["module", "names", "level"]);
node_init!(
    init_FunctionDef,
    [
        "name",
        "args",
        "body",
        "decorator_list",
        "returns",
        "type_comment",
        "type_params",
    ]
);
node_init!(
    init_AsyncFunctionDef,
    [
        "name",
        "args",
        "body",
        "decorator_list",
        "returns",
        "type_comment",
        "type_params",
    ]
);
node_init!(
    init_ClassDef,
    [
        "name",
        "bases",
        "keywords",
        "body",
        "decorator_list",
        "type_params",
    ]
);
node_init!(init_With, ["items", "body", "type_comment"]);
node_init!(init_AsyncWith, ["items", "body", "type_comment"]);
node_init!(init_Match, ["subject", "cases"]);
node_init!(init_match_case, ["pattern", "guard", "body"]);
node_init!(init_AugAssign, ["target", "op", "value"]);
node_init!(init_AnnAssign, ["target", "annotation", "value", "simple"]);
node_init!(init_Delete, ["targets"]);
node_init!(init_Global, ["names"]);
node_init!(init_Nonlocal, ["names"]);
node_init!(init_Pass, []);
node_init!(init_Break, []);
node_init!(init_Continue, []);
node_init!(init_Yield, ["value"]);
node_init!(init_YieldFrom, ["value"]);
node_init!(init_Await, ["value"]);
node_init!(init_Lambda, ["args", "body"]);
node_init!(init_JoinedStr, ["values"]);
node_init!(init_FormattedValue, ["value", "conversion", "format_spec"]);
node_init!(init_comprehension, ["target", "iter", "ifs", "is_async"]);
node_init!(
    init_arguments,
    [
        "posonlyargs",
        "args",
        "vararg",
        "kwonlyargs",
        "kw_defaults",
        "kwarg",
        "defaults",
    ]
);
node_init!(init_alias, ["name", "asname"]);
node_init!(init_withitem, ["context_expr", "optional_vars"]);
node_init!(init_TypeAlias, ["name", "type_params", "value"]);
node_init!(init_TypeVar, ["name", "bound", "default_value"]);
node_init!(init_ParamSpec, ["name", "default_value"]);
node_init!(init_TypeVarTuple, ["name", "default_value"]);
node_init!(init_Assign, ["targets", "value", "type_comment"]);
node_init!(init_NamedExpr, ["target", "value"]);
node_init!(init_TypeIgnore, ["lineno", "tag"]);
node_init!(init_TryStar, ["body", "handlers", "orelse", "finalbody"]);
node_init!(
    init_AsyncFor,
    ["target", "iter", "body", "orelse", "type_comment"]
);
node_init!(init_MatchValue, ["value"]);
node_init!(init_MatchSingleton, ["value"]);
node_init!(init_MatchSequence, ["patterns"]);
node_init!(init_MatchMapping, ["keys", "patterns", "rest"]);
node_init!(
    init_MatchClass,
    ["cls", "patterns", "kwd_attrs", "kwd_patterns"]
);
node_init!(init_MatchStar, ["name"]);
node_init!(init_MatchAs, ["pattern", "name"]);
node_init!(init_MatchOr, ["patterns"]);
node_init!(init_ListComp, ["elt", "generators"]);
node_init!(init_SetComp, ["elt", "generators"]);
node_init!(init_DictComp, ["key", "value", "generators"]);
node_init!(init_GeneratorExp, ["elt", "generators"]);

/// Holder base classes exposed on the module (`ast.expr`, `ast.operator`, ...).
///
/// `comprehension`, `arguments` and `alias` are concrete node classes (as in
/// CPython), so they are not holder bases here.
const BASE_CLASSES: &[&str] = &[
    "AST",
    "mod",
    "stmt",
    "expr",
    "expr_context",
    "boolop",
    "operator",
    "unaryop",
    "cmpop",
    "excepthandler",
    "type_param",
    "type_ignore",
    "pattern",
];

/// Operator and context node classes, with their holder base.
const OPERATOR_CLASSES: &[(&str, &str)] = &[
    ("Add", "operator"),
    ("Sub", "operator"),
    ("Mult", "operator"),
    ("MatMult", "operator"),
    ("Div", "operator"),
    ("Mod", "operator"),
    ("Pow", "operator"),
    ("LShift", "operator"),
    ("RShift", "operator"),
    ("BitOr", "operator"),
    ("BitXor", "operator"),
    ("BitAnd", "operator"),
    ("FloorDiv", "operator"),
    ("UAdd", "unaryop"),
    ("USub", "unaryop"),
    ("Invert", "unaryop"),
    ("Not", "unaryop"),
    ("And", "boolop"),
    ("Or", "boolop"),
    ("Eq", "cmpop"),
    ("NotEq", "cmpop"),
    ("Lt", "cmpop"),
    ("LtE", "cmpop"),
    ("Gt", "cmpop"),
    ("GtE", "cmpop"),
    ("Is", "cmpop"),
    ("IsNot", "cmpop"),
    ("In", "cmpop"),
    ("NotIn", "cmpop"),
    ("Load", "expr_context"),
    ("Store", "expr_context"),
    ("Del", "expr_context"),
];

struct Registry {
    generation: u64,
    ast_class: i64,
    /// Unique value used as the class-call default for omitted sequence
    /// fields; the `__init__` trampoline replaces it with a fresh list.
    sequence_default: i64,
    bases: HashMap<&'static str, i64>,
    nodes: HashMap<&'static str, i64>,
    operators: HashMap<&'static str, i64>,
    visitor: i64,
    transformer: i64,
}

static REGISTRY: LazyLock<Mutex<Option<Registry>>> = LazyLock::new(|| Mutex::new(None));

fn registry_lock() -> std::sync::MutexGuard<'static, Option<Registry>> {
    REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Builds (or rebuilds after a runtime reset) the stable class values.
fn ensure_registry() {
    let generation = heap::generation();
    {
        let guard = registry_lock();
        if guard
            .as_ref()
            .is_some_and(|registry| registry.generation == generation)
        {
            return;
        }
    }
    let registry = build_registry(generation);
    *registry_lock() = Some(registry);
}

fn build_registry(generation: u64) -> Registry {
    let sequence_default = value::tuple_new(Vec::new());
    heap::add_thread_root(sequence_default);
    // CPython's `ast.AST` base declares `_fields = ()`; node classes override
    // it and operator/context leaves inherit the empty tuple.
    let empty_fields = value::tuple_new(Vec::new());
    heap::add_thread_root(empty_fields);
    // CPython's `AST` classes declare `_attributes`: the position attributes
    // the parser fills in. `NodeVisitor`/`NodeTransformer` and helpers such as
    // `fix_missing_locations` consult it, so expose it on the base classes.
    let position_attributes = {
        let roots = heap::root_values(&[]);
        let mut names = Vec::new();
        for field in ["lineno", "col_offset", "end_lineno", "end_col_offset"] {
            let name = value::str_alloc(field.to_string());
            heap::root_values(&[name]);
            names.push(name);
        }
        let tuple = value::tuple_new(names);
        heap::release_roots(roots);
        heap::add_thread_root(tuple);
        tuple
    };
    let lineno_attribute = {
        let roots = heap::root_values(&[]);
        let name = value::str_alloc("lineno".to_string());
        heap::root_values(&[name]);
        let tuple = value::tuple_new(vec![name]);
        heap::release_roots(roots);
        heap::add_thread_root(tuple);
        tuple
    };
    let ast_class = value::class_new_full(
        "AST".to_string(),
        NONE,
        Vec::new(),
        vec![
            ("_fields".to_string(), empty_fields),
            ("_attributes".to_string(), empty_fields),
        ],
    );
    heap::add_thread_root(ast_class);
    let mut bases = HashMap::new();
    bases.insert("AST", ast_class);
    for name in BASE_CLASSES.iter().copied().filter(|name| *name != "AST") {
        let attributes = match name {
            "stmt" | "expr" | "pattern" | "excepthandler" | "type_param" => position_attributes,
            "type_ignore" => lineno_attribute,
            _ => empty_fields,
        };
        let class = value::class_new_full(
            name.to_string(),
            ast_class,
            Vec::new(),
            vec![("_attributes".to_string(), attributes)],
        );
        heap::add_thread_root(class);
        bases.insert(name, class);
    }
    let mut nodes = HashMap::new();
    for spec in NODE_SPECS {
        let base = *bases.get(spec.base).unwrap_or(&ast_class);
        let init = value::native_function_new("ast", "_ast_node_init", usize::MAX);
        let list_fields = list_fields_for(spec.name);
        let mut signature = Vec::with_capacity(spec.fields.len() + 2);
        signature.push(value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        });
        for field in spec.fields {
            let default = if list_fields.contains(field) {
                sequence_default
            } else {
                NONE
            };
            signature.push(value::ParamMeta {
                name: (*field).to_string(),
                kind: ParamKind::Positional,
                default: Some(default),
            });
        }
        signature.push(value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        });
        value::function_set_signature(init, signature);
        value::function_set_full_entry(init, spec.init as usize);
        // `_fields` is the CPython class attribute listing the node fields in
        // order; `doctest`/`inspect` walk it generically.
        let name_roots = heap::root_values(&[]);
        let mut names = Vec::with_capacity(spec.fields.len());
        for field in spec.fields {
            let name = value::str_alloc((*field).to_string());
            heap::root_values(&[name]);
            names.push(name);
        }
        let fields_tuple = value::tuple_new(names);
        heap::release_roots(name_roots);
        heap::add_thread_root(fields_tuple);
        let mut class_attributes = vec![("_fields".to_string(), fields_tuple)];
        if matches!(spec.name, "keyword" | "arg" | "alias" | "comprehension") {
            class_attributes.push(("_attributes".to_string(), position_attributes));
        }
        let class = value::class_new_full(
            spec.name.to_string(),
            base,
            vec![("__init__".to_string(), init, hydro_ir::MethodKind::Normal)],
            class_attributes,
        );
        heap::add_thread_root(class);
        nodes.insert(spec.name, class);
    }
    // The capitalized spellings share the canonical class, so `isinstance`
    // and `ast.MatchCase is ast.match_case` behave consistently.
    for (alias, canonical) in NODE_ALIASES {
        if let Some(&class) = nodes.get(*canonical) {
            nodes.insert(*alias, class);
        }
    }
    let mut operators = HashMap::new();
    // Operator/context nodes are leaf classes: CPython exposes `_fields = ()`
    // on them, and generic AST walkers (`ast.dump`, `test.support.ast_helper`)
    // read `_fields` from every node instance.
    for (name, base) in OPERATOR_CLASSES {
        let base = *bases.get(*base).unwrap_or(&ast_class);
        let class = value::class_new_full(
            (*name).to_string(),
            base,
            Vec::new(),
            vec![("_fields".to_string(), empty_fields)],
        );
        heap::add_thread_root(class);
        operators.insert(*name, class);
    }
    let visit = value::native_function_new("ast", "_node_visit", 2);
    let generic = value::native_function_new("ast", "_node_generic_visit", 2);
    let visitor = value::class_new(
        "NodeVisitor".to_string(),
        ast_class,
        vec![
            ("visit".to_string(), visit),
            ("generic_visit".to_string(), generic),
        ],
    );
    heap::add_thread_root(visitor);
    let visit = value::native_function_new("ast", "_node_visit", 2);
    let generic = value::native_function_new("ast", "_node_generic_visit", 2);
    let transformer = value::class_new(
        "NodeTransformer".to_string(),
        visitor,
        vec![
            ("visit".to_string(), visit),
            ("generic_visit".to_string(), generic),
        ],
    );
    heap::add_thread_root(transformer);
    Registry {
        generation,
        ast_class,
        sequence_default,
        bases,
        nodes,
        operators,
        visitor,
        transformer,
    }
}

/// Copies a registry value out and keeps it alive on the calling thread.
fn rooted(class: i64, ast: i64) -> i64 {
    heap::add_thread_root(ast);
    heap::add_thread_root(class);
    class
}

fn ast_class_handle() -> Option<i64> {
    ensure_registry();
    let guard = registry_lock();
    let registry = guard.as_ref()?;
    Some(rooted(registry.ast_class, registry.ast_class))
}

fn base_class(name: &str) -> Option<i64> {
    ensure_registry();
    let guard = registry_lock();
    let registry = guard.as_ref()?;
    let class = *registry.bases.get(name)?;
    Some(rooted(class, registry.ast_class))
}

fn node_class(name: &str) -> Option<i64> {
    ensure_registry();
    let guard = registry_lock();
    let registry = guard.as_ref()?;
    let class = *registry.nodes.get(name)?;
    Some(rooted(class, registry.ast_class))
}

fn operator_class(name: &str) -> Option<i64> {
    ensure_registry();
    let guard = registry_lock();
    let registry = guard.as_ref()?;
    let class = *registry.operators.get(name)?;
    Some(rooted(class, registry.ast_class))
}

fn visitor_class(name: &str) -> Option<i64> {
    ensure_registry();
    let guard = registry_lock();
    let registry = guard.as_ref()?;
    let class = match name {
        "NodeVisitor" => registry.visitor,
        "NodeTransformer" => registry.transformer,
        _ => return None,
    };
    Some(rooted(class, registry.ast_class))
}

/// The class value for `ast.<name>`, if it is one of the stable AST classes.
///
/// `modules::module_get_by_name` consults this before materialising a function
/// spec, so `isinstance(node, ast.Name)` and `class X(ast.NodeTransformer)`
/// see real classes while `ast.Name(...)` still lowers as a module call.
pub(crate) fn class_value(module: &str, name: &str) -> Option<i64> {
    if module != "ast" {
        return None;
    }
    if name == "AST" {
        return ast_class_handle();
    }
    visitor_class(name)
        .or_else(|| base_class(name))
        .or_else(|| operator_class(name))
        .or_else(|| node_class(name))
}

/// Dispatches a native `ast` function. Arity is enforced by the central spec.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    if node_spec(function).is_some() {
        return build_node(function, args, &[]);
    }
    if OPERATOR_CLASSES.iter().any(|(name, _)| *name == function) {
        if !args.is_empty() {
            return type_error(&format!("{function}() takes no arguments"));
        }
        return operator_instance(function).unwrap_or(NONE);
    }
    match function {
        "literal_eval" => literal_eval(args.first().copied().unwrap_or(NONE)),
        "parse" => parse_source(args, &[]),
        "unparse" => unparse(args),
        "walk" => walk(args),
        "copy_location" => copy_location(args),
        "fix_missing_locations" => fix_missing_locations(args),
        "_node_visit" => match (args.first(), args.get(1)) {
            (Some(&visitor), Some(&node)) => visit_node(visitor, node),
            _ => type_error("visit() missing argument"),
        },
        "_node_generic_visit" => match (args.first(), args.get(1)) {
            (Some(&visitor), Some(&node)) => generic_visit(visitor, node),
            _ => type_error("generic_visit() missing argument"),
        },
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'ast' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware dispatch: node constructors and `parse`.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if node_spec(function).is_some() {
        return build_node(function, args, keywords);
    }
    if OPERATOR_CLASSES.iter().any(|(name, _)| *name == function) {
        if !args.is_empty() || !keywords.is_empty() {
            return type_error(&format!("{function}() takes no arguments"));
        }
        return operator_instance(function).unwrap_or(NONE);
    }
    match function {
        "parse" => parse_source(args, keywords),
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'ast' has no attribute '{function}'"),
        ),
    }
}

/// Materialises an operator/context instance (`ast.Add()`, `ast.Load()`).
fn operator_instance(name: &str) -> Option<i64> {
    let class = operator_class(name)?;
    let instance = value::instance_new(class);
    protect_parsed_node(instance);
    Some(instance)
}

/// Constructs one node from positional fields and CPython-style keywords.
fn build_node(name: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(spec) = node_spec(name) else {
        return exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'ast' has no attribute '{name}'"),
        );
    };
    let node_name = spec.name;
    if args.len() > spec.fields.len() {
        return type_error(&format!(
            "{node_name}() takes at most {} arguments ({} given)",
            spec.fields.len(),
            args.len()
        ));
    }
    // Duplicate positional/keyword spelling of the same field.
    for (index, field) in spec.fields.iter().enumerate() {
        if index < args.len()
            && keywords
                .iter()
                .any(|(keyword, _)| keyword.as_str() == *field)
        {
            return type_error(&format!(
                "{node_name}() got multiple values for argument '{field}'"
            ));
        }
    }
    // An unknown keyword is a construction error, not a fabricated attribute.
    for (keyword, _) in keywords {
        if !spec.fields.contains(&keyword.as_str()) {
            return type_error(&format!(
                "{node_name}.__init__() got an unexpected keyword argument '{keyword}'"
            ));
        }
    }
    let mut extra = keywords.to_vec();
    let list_fields = list_fields_for(node_name);
    // Arguments and keyword values live in Rust memory while the instance
    // attribute table allocates; root them before any further allocation.
    let mut inputs: Vec<i64> = args.to_vec();
    inputs.extend(keywords.iter().map(|(_, value)| *value));
    let roots = heap::root_values(&inputs);
    let mut fields: Vec<(&'static str, i64)> = Vec::with_capacity(spec.fields.len());
    for (index, field) in spec.fields.iter().enumerate() {
        let value = if let Some(&value) = args.get(index) {
            value
        } else if let Some(position) = extra
            .iter()
            .position(|(keyword, _)| keyword.as_str() == *field)
        {
            extra.remove(position).1
        } else if list_fields.contains(field) {
            // CPython sequence fields default to a fresh empty list. Root the
            // new list until the instance owns it (released with `roots`).
            let list = value::list_new(Vec::new());
            heap::root_values(&[list]);
            list
        } else {
            NONE
        };
        fields.push((*field, value));
    }
    let Some(class) = node_class(node_name) else {
        heap::release_roots(roots);
        return type_error(&format!("unknown AST node '{node_name}'"));
    };
    let instance = value::instance_new(class);
    for (field, item) in fields {
        value::instance_setattr(instance, field.to_string(), item);
    }
    heap::release_roots(roots);
    // Protect the finished node only after the caller's root marker is
    // released; pushing it earlier would be truncated by `release_roots`.
    protect_parsed_node(instance);
    instance
}

// ---------------------------------------------------------------------------
// ast.parse
// ---------------------------------------------------------------------------

/// `ast.parse(source, filename='<unknown>', mode='exec', *, type_comments=False,
/// feature_version=None)`.
fn parse_source(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut source = args.first().copied();
    let mut filename = args.get(1).copied().unwrap_or(NONE);
    let mut mode = args.get(2).copied().unwrap_or(NONE);
    let mut type_comments = args.get(3).copied().unwrap_or(NONE);
    let mut feature_version = args.get(4).copied().unwrap_or(NONE);
    for (keyword, value) in keywords {
        let value = *value;
        match keyword.as_str() {
            "source" => source = Some(value),
            "filename" => filename = value,
            "mode" => mode = value,
            "type_comments" => type_comments = value,
            "feature_version" => feature_version = value,
            other => {
                return type_error(&format!(
                    "parse() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    let Some(source_value) = source else {
        return type_error("parse() argument 'source' must be a string");
    };
    // `compile()` — and therefore `ast.parse` — accepts an AST object as its
    // source and hands it back (after validation). Tests build a `Module` by
    // hand, run `fix_missing_locations`, then round-trip it through `parse`.
    if is_ast_instance(source_value) {
        return source_value;
    }
    let Some(source) = value::as_str(source_value) else {
        return type_error("parse() argument 'source' must be a string");
    };
    let filename = match filename {
        NONE => "<unknown>".to_string(),
        value => match value::as_str(value) {
            Some(text) => text.to_string(),
            None => return type_error("parse() argument 'filename' must be a string"),
        },
    };
    let mode = match mode {
        NONE => "exec".to_string(),
        value => match value::as_str(value) {
            Some(text) => text.to_string(),
            None => return type_error("parse() argument 'mode' must be a string"),
        },
    };
<<<<<<< HEAD
    if type_comments != NONE && type_comments != value::FALSE && type_comments != value::TRUE {
        return type_error("parse() argument 'type_comments' must be a bool");
    }
    let type_comments = type_comments == value::TRUE;
=======
    let collect_type_comments = type_comments != NONE && value::truthy(type_comments);
>>>>>>> main
    if feature_version != NONE && !valid_feature_version(feature_version) {
        return type_error("parse() argument 'feature_version' must be an int or a version tuple");
    }
    let version = feature_minor(feature_version);
    let source = source.to_string();
    // Parsed nodes are accumulated in Rust-side vectors the collector cannot
    // scan; root each one until the parse returns so a collection mid-parse
    // cannot free a node that is not yet attached to its parent.
    let _protection = ParseProtection::enter();
    match mode.as_str() {
<<<<<<< HEAD
        "eval" => parse_expression_source(&source, &filename),
        "exec" => parse_module_source(&source, &filename, type_comments),
        "single" => parse_interactive_source(&source, &filename, type_comments),
        "func_type" => parse_function_type_source(&source, &filename),
=======
        "eval" => parse_expression_source(&source, &filename, version),
        "exec" | "single" => {
            parse_module_source(&source, &filename, collect_type_comments, version)
        }
        "func_type" => parse_func_type_source(&source, &filename),
>>>>>>> main
        other => exc::raise_with_message(VALUE_ERROR, &format!("unknown parse mode {other:?}")),
    }
}

/// Current CPython minor version assumed when `feature_version` is omitted.
const DEFAULT_FEATURE_MINOR: u16 = 14;

/// The Python minor version a `feature_version` argument selects.
fn feature_minor(version_value: i64) -> u16 {
    let clamp = |number: i64| number.clamp(0, i64::from(u16::MAX)) as u16;
    if version_value == NONE {
        return DEFAULT_FEATURE_MINOR;
    }
    if let Some(number) = value::as_integer(version_value) {
        return clamp(number);
    }
    let items = value::as_tuple(version_value)
        .map(|items| items.to_vec())
        .or_else(|| value::as_list(version_value).map(|items| items.to_vec()));
    if let Some(items) = items {
        if let Some(number) = items.get(1).and_then(|item| value::as_integer(*item)) {
            return clamp(number);
        }
    }
    DEFAULT_FEATURE_MINOR
}

fn valid_feature_version(value: i64) -> bool {
    if value::as_integer(value).is_some() {
        return true;
    }
    let items = if let Some(items) = value::as_tuple(value) {
        items.to_vec()
    } else if let Some(items) = value::as_list(value) {
        items.to_vec()
    } else {
        return false;
    };
    (items.len() == 2 || items.len() == 3)
        && items.iter().all(|item| value::as_integer(*item).is_some())
}

fn syntax_error(filename: &str, message: &str) -> i64 {
    exc::raise_with_message(SYNTAX_ERROR, &format!("{filename}: {message}"))
}

<<<<<<< HEAD
fn parse_expression_source(source: &str, filename: &str) -> i64 {
    set_line_context(source, &text_positions(source, 1, 0));
    let expression = match parse_testlist(source) {
=======
/// One `#` comment, stored without the leading `#`.
struct SourceComment {
    text: String,
}

/// The code and trailing comment of one physical line inside a logical line.
/// `start`/`end` are character offsets into [`LogicalLine::code`].
struct PhysicalPart {
    number: usize,
    start: usize,
    end: usize,
    comment: Option<SourceComment>,
}

/// One logical source line: the physical lines joined at bracket/backslash
/// continuations, with comments removed and indentation recorded separately.
struct LogicalLine {
    indent: usize,
    code: String,
    parts: Vec<PhysicalPart>,
}

impl LogicalLine {
    fn trimmed(&self) -> &str {
        self.code.trim()
    }

    fn last_comment(&self) -> Option<&str> {
        self.parts
            .last()
            .and_then(|part| part.comment.as_ref())
            .map(|comment| comment.text.as_str())
    }

    /// Index of the physical part that contains `offset`. An offset on a part
    /// boundary belongs to the earlier part (the token ended there).
    fn part_index_for_offset(&self, offset: usize) -> Option<usize> {
        for (index, part) in self.parts.iter().enumerate() {
            if offset < part.end {
                return Some(index);
            }
        }
        if self.parts.is_empty() {
            None
        } else {
            Some(self.parts.len() - 1)
        }
    }
}

/// Accumulates physical lines into logical lines while scanning the source.
struct LineAccumulator {
    lines: Vec<LogicalLine>,
    code: Vec<char>,
    parts: Vec<PhysicalPart>,
    part_start: usize,
    part_number: usize,
    indent: usize,
    indent_known: bool,
    comment: Option<SourceComment>,
    depth: i32,
    quote: Option<char>,
    triple: bool,
    escaped: bool,
    at_line_start: bool,
    leading: usize,
}

impl LineAccumulator {
    fn new() -> LineAccumulator {
        LineAccumulator {
            lines: Vec::new(),
            code: Vec::new(),
            parts: Vec::new(),
            part_start: 0,
            part_number: 1,
            indent: 0,
            indent_known: false,
            comment: None,
            depth: 0,
            quote: None,
            triple: false,
            escaped: false,
            at_line_start: true,
            leading: 0,
        }
    }

    fn end_part(&mut self) {
        self.parts.push(PhysicalPart {
            number: self.part_number,
            start: self.part_start,
            end: self.code.len(),
            comment: self.comment.take(),
        });
        self.part_start = self.code.len();
    }

    fn finish_line(&mut self, next_physical_line: bool) {
        self.end_part();
        let has_comment = self.parts.iter().any(|part| part.comment.is_some());
        if !self.code.is_empty() || has_comment {
            let line = LogicalLine {
                indent: self.indent,
                code: self.code.iter().collect(),
                parts: std::mem::take(&mut self.parts),
            };
            self.lines.push(line);
        } else {
            self.parts.clear();
        }
        self.code.clear();
        self.part_start = 0;
        self.indent = 0;
        self.indent_known = false;
        self.leading = 0;
        if next_physical_line {
            self.part_number += 1;
            self.at_line_start = true;
        } else {
            // A top-level `;` ends the statement but not the physical line.
            self.at_line_start = false;
            self.indent_known = true;
        }
    }

    /// Continues the logical line on a new physical line at `separator`.
    fn continue_line(&mut self, separator: char) {
        self.end_part();
        self.code.push(separator);
        self.part_start = self.code.len();
        self.part_number += 1;
        self.at_line_start = true;
        self.leading = 0;
    }
}

/// Splits `source` into logical lines, keeping comments per physical line.
fn build_logical_lines(source: &str) -> Vec<LogicalLine> {
    let chars: Vec<char> = source.chars().collect();
    let mut acc = LineAccumulator::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];

        // Skip the indentation of each physical line, but never string content.
        if acc.at_line_start && acc.quote.is_none() {
            if ch == ' ' || ch == '\t' || ch == '\r' {
                acc.leading += 1;
                index += 1;
                continue;
            }
            acc.at_line_start = false;
            if ch != '\n' && !acc.indent_known {
                acc.indent = acc.leading;
                acc.indent_known = true;
            }
        }

        if let Some(quote) = acc.quote {
            acc.code.push(ch);
            index += 1;
            if acc.escaped {
                acc.escaped = false;
            } else if ch == '\\' {
                acc.escaped = true;
            } else if ch == '\n' {
                acc.end_part();
                acc.part_number += 1;
                acc.at_line_start = true;
                acc.leading = 0;
            } else if ch == quote {
                if acc.triple {
                    if index + 1 < chars.len()
                        && chars[index] == quote
                        && chars[index + 1] == quote
                    {
                        acc.code.push(quote);
                        acc.code.push(quote);
                        index += 2;
                        acc.quote = None;
                        acc.triple = false;
                    }
                } else {
                    acc.quote = None;
                    acc.triple = false;
                }
            }
            continue;
        }

        match ch {
            '#' => {
                index += 1;
                let mut text = String::new();
                while index < chars.len() && chars[index] != '\n' {
                    if chars[index] != '\r' {
                        text.push(chars[index]);
                    }
                    index += 1;
                }
                acc.comment = Some(SourceComment { text });
            }
            '\n' => {
                if acc.depth > 0 {
                    acc.continue_line(' ');
                } else {
                    acc.finish_line(true);
                }
                index += 1;
            }
            ';' if acc.depth == 0 => {
                acc.finish_line(false);
                index += 1;
            }
            '\\' if index + 1 < chars.len() && chars[index + 1] == '\n' => {
                acc.continue_line(' ');
                index += 2;
            }
            quote @ ('\'' | '"') => {
                acc.code.push(quote);
                let triple = index + 2 < chars.len()
                    && chars[index + 1] == quote
                    && chars[index + 2] == quote;
                if triple {
                    acc.code.push(quote);
                    acc.code.push(quote);
                    index += 3;
                    acc.triple = true;
                } else {
                    index += 1;
                    acc.triple = false;
                }
                acc.quote = Some(quote);
                acc.escaped = false;
            }
            '(' | '[' | '{' => {
                acc.depth += 1;
                acc.code.push(ch);
                index += 1;
            }
            ')' | ']' | '}' => {
                acc.depth = (acc.depth - 1).max(0);
                acc.code.push(ch);
                index += 1;
            }
            _ => {
                acc.code.push(ch);
                index += 1;
            }
        }
    }
    acc.finish_line(true);
    acc.lines
}

/// Splits a `# type:` comment into `(is_ignore, text)`.
///
/// `text` is the type comment itself or, for `# type: ignore[...]`, the tag
/// after `ignore` (kept verbatim, including its leading space).
fn split_type_comment(comment: &str) -> Option<(bool, &str)> {
    let rest = comment.trim_start().strip_prefix("type:")?;
    let rest = rest.trim_start();
    if rest == "ignore"
        || rest.starts_with("ignore ")
        || rest.starts_with("ignore[")
        || rest.starts_with("ignore=")
    {
        Some((true, &rest["ignore".len()..]))
    } else {
        Some((false, rest))
    }
}

fn is_identifier_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn char_slice(chars: &[char], start: usize, end: usize) -> String {
    chars[start..end].iter().collect()
}

fn skip_char_spaces(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    index
}

fn trim_char_range(chars: &[char], mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end && chars[start].is_whitespace() {
        start += 1;
    }
    while end > start && chars[end - 1].is_whitespace() {
        end -= 1;
    }
    (start, end)
}

/// Index of the bracket matching the one at `open`.
fn matching_close(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut index = open;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// Splits `chars` at each top-level `separator`, returning character ranges.
fn split_top_level_ranges(chars: &[char], separator: char) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if ch == separator && depth == 0 => {
                ranges.push((start, index));
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    ranges.push((start, chars.len()));
    ranges
}

/// Finds `needle` at bracket depth zero, outside strings, as a whole word.
fn find_top_level_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut index = 0usize;
    while index < haystack.len() {
        let ch = haystack[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                index += 1;
                continue;
            }
            '(' | '[' | '{' => {
                depth += 1;
                index += 1;
                continue;
            }
            ')' | ']' | '}' => {
                depth -= 1;
                index += 1;
                continue;
            }
            _ => {}
        }
        if depth == 0 && haystack[index..].starts_with(needle) {
            let after = index + needle.len();
            let before_ok = index == 0 || !is_identifier_char(haystack[index - 1]);
            let after_ok = after >= haystack.len() || !is_identifier_char(haystack[after]);
            if before_ok && after_ok {
                return Some(index);
            }
        }
        index += 1;
    }
    None
}

/// The first word of a statement.
fn first_word(code: &str) -> &str {
    let end = code
        .char_indices()
        .find(|(_, ch)| !is_identifier_char(*ch))
        .map_or(code.len(), |(index, _)| index);
    &code[..end]
}

/// A top-level augmented-assignment operator: `(position, node name, length)`.
fn find_augassign(chars: &[char]) -> Option<(usize, &'static str, usize)> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                index += 1;
                continue;
            }
            '(' | '[' | '{' => {
                depth += 1;
                index += 1;
                continue;
            }
            ')' | ']' | '}' => {
                depth -= 1;
                index += 1;
                continue;
            }
            _ => {}
        }
        if depth == 0 {
            let next = chars.get(index + 1).copied().unwrap_or(' ');
            let third = chars.get(index + 2).copied().unwrap_or(' ');
            let operator = match (ch, next) {
                ('/', '/') if third == '=' => Some(("FloorDiv", 3)),
                ('*', '*') if third == '=' => Some(("Pow", 3)),
                ('<', '<') if third == '=' => Some(("LShift", 3)),
                ('>', '>') if third == '=' => Some(("RShift", 3)),
                ('+', '=') => Some(("Add", 2)),
                ('-', '=') => Some(("Sub", 2)),
                ('*', '=') => Some(("Mult", 2)),
                ('@', '=') => Some(("MatMult", 2)),
                ('/', '=') => Some(("Div", 2)),
                ('%', '=') => Some(("Mod", 2)),
                ('&', '=') => Some(("BitAnd", 2)),
                ('|', '=') => Some(("BitOr", 2)),
                ('^', '=') => Some(("BitXor", 2)),
                _ => None,
            };
            if let Some(found) = operator {
                return Some((index, found.0, found.1));
            }
        }
        index += 1;
    }
    None
}

/// Character positions of the top-level assignment `=` signs.
fn find_assignment_equals(chars: &[char]) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                index += 1;
                continue;
            }
            '(' | '[' | '{' => {
                depth += 1;
                index += 1;
                continue;
            }
            ')' | ']' | '}' => {
                depth -= 1;
                index += 1;
                continue;
            }
            _ => {}
        }
        if ch == '=' && depth == 0 {
            let previous = index.checked_sub(1).map_or(' ', |before| chars[before]);
            let next = chars.get(index + 1).copied().unwrap_or(' ');
            let part_of_operator = matches!(
                previous,
                '=' | '<' | '>' | '!' | '+' | '-' | '*' | '/' | '%' | '@' | '&' | '|' | '^' | ':'
                    | '~'
            );
            if next != '=' && !part_of_operator {
                positions.push(index);
            }
        }
        index += 1;
    }
    positions
}

/// Statement source without the trailing `:` that opens its suite.
fn header_without_colon(line: &LogicalLine) -> Result<Vec<char>, ParseFailure> {
    let mut chars: Vec<char> = line.trimmed().chars().collect();
    while chars.last().is_some_and(|ch| ch.is_whitespace()) {
        chars.pop();
    }
    if chars.pop() != Some(':') {
        return Err(ParseFailure::Syntax("invalid syntax".to_string()));
    }
    while chars.last().is_some_and(|ch| ch.is_whitespace()) {
        chars.pop();
    }
    Ok(chars)
}

/// The part of `header` after `keyword`, trimmed.
fn strip_keyword_prefix(header: &[char], keyword: &str) -> Vec<char> {
    let length = keyword.chars().count();
    let rest = if header.len() >= length {
        &header[length..]
    } else {
        &[]
    };
    let (start, end) = trim_char_range(rest, 0, rest.len());
    rest[start..end].to_vec()
}

fn is_reserved_identifier(name: &str) -> bool {
    matches!(
        name,
        "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

/// Keywords handled by the runtime AST surface but not by its statement
/// subset; they surface as a tagged `NotImplementedError`.
fn unsupported_keyword(word: &str) -> Option<&'static str> {
    const KEYWORDS: &[&str] = &[
        "class", "import", "from", "if", "elif", "else", "raise", "assert", "del", "global",
        "nonlocal", "yield", "match", "case", "lambda", "except", "finally",
    ];
    KEYWORDS.iter().copied().find(|keyword| *keyword == word)
}

enum ParseFailure {
    /// Reported with the source filename prefix.
    Syntax(String),
    /// Reported verbatim (CPython's message is the whole `SyntaxError` text).
    Message(String),
    Unsupported(&'static str),
}

fn parse_expression_source(source: &str, filename: &str, version: u16) -> i64 {
    let mut parser = ExprParser::new_with_version(source, version);
    let expression = match parser.parse_eval() {
>>>>>>> main
        Ok(value) => value,
        Err(StatementError::Unsupported(_)) | Err(StatementError::Syntax(_)) => {
            return syntax_error(filename, "invalid syntax");
        }
    };
    let node = build_node("Expression", &[expression], &[]);
    fill_missing_positions(node, 1, 0, 1, 0, 0);
    let source = value::str_alloc(source.trim().to_string());
    let roots = heap::root_values(&[node, source]);
    value::instance_setattr(node, "_source".to_string(), source);
    heap::release_roots(roots);
    node
}

<<<<<<< HEAD
fn parse_module_source(source: &str, filename: &str, type_comments: bool) -> i64 {
    let mut parser = ModuleParser::new(source, type_comments);
    let body = match parser.parse_module() {
        Ok(body) => body,
        Err(StatementError::Unsupported(keyword)) => {
=======
fn parse_module_source(source: &str, filename: &str, type_comments: bool, version: u16) -> i64 {
    let lines = build_logical_lines(source);
    let mut parser = StatementParser {
        lines: &lines,
        index: 0,
        version,
        type_comments,
        type_ignores: Vec::new(),
    };
    let (body, type_ignores) = match parser.parse_module() {
        Ok(result) => result,
        Err(ParseFailure::Syntax(message)) => return syntax_error(filename, &message),
        Err(ParseFailure::Message(message)) => {
            return exc::raise_with_message(SYNTAX_ERROR, &message)
        }
        Err(ParseFailure::Unsupported(keyword)) => {
>>>>>>> main
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                &format!(
                    "ast.parse() does not support the '{keyword}' statement in Hydro's runtime AST surface"
                ),
            )
        }
<<<<<<< HEAD
        Err(StatementError::Syntax(message)) => return syntax_error(filename, &message),
    };
    let type_ignores = value::list_new(parser.type_ignores);
    let node = build_node("Module", &[value::list_new(body), type_ignores], &[]);
    fill_missing_positions(node, 1, 0, 1, 0, 0);
=======
    };
    let body = value::list_new(body);
    let type_ignores = value::list_new(type_ignores);
    let node = build_node("Module", &[body, type_ignores], &[]);
>>>>>>> main
    let source_value = value::str_alloc(source.to_string());
    let roots = heap::root_values(&[node, source_value]);
    value::instance_setattr(node, "_source".to_string(), source_value);
    heap::release_roots(roots);
    node
}

<<<<<<< HEAD
fn parse_interactive_source(source: &str, filename: &str, type_comments: bool) -> i64 {
    let mut parser = ModuleParser::new(source, type_comments);
    let body = match parser.parse_module() {
        Ok(body) => body,
        Err(StatementError::Unsupported(keyword)) => {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                &format!(
                    "ast.parse() does not support the '{keyword}' statement in Hydro's runtime AST surface"
                ),
            )
        }
        Err(StatementError::Syntax(message)) => return syntax_error(filename, &message),
    };
    let node = build_node("Interactive", &[value::list_new(body)], &[]);
    fill_missing_positions(node, 1, 0, 1, 0, 0);
    let source_value = value::str_alloc(source.to_string());
    let roots = heap::root_values(&[node, source_value]);
    value::instance_setattr(node, "_source".to_string(), source_value);
    heap::release_roots(roots);
    node
}

/// `ast.parse(source, mode='func_type')`: a PEP 484 function type comment
/// such as `(int, str) -> None`, wrapped in an `Expression`.
fn parse_function_type_source(source: &str, filename: &str) -> i64 {
    let source = source.trim();
    set_line_context(source, &text_positions(source, 1, 0));
    let Some(arrow) = top_level_positions(source)
        .into_iter()
        .find(|(offset, ch)| *ch == '-' && source[*offset..].starts_with("->"))
        .map(|(offset, _)| offset)
    else {
        return syntax_error(filename, "expected '->' in a function type");
    };
    let mut arguments = source[..arrow].trim();
    if arguments.starts_with('(') && arguments.ends_with(')') {
        arguments = &arguments[1..arguments.len() - 1];
    }
    let mut argtypes = Vec::new();
    for part in split_top_level(arguments, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match expression_text(part) {
            Ok(node) => argtypes.push(node),
            Err(StatementError::Syntax(message)) => return syntax_error(filename, &message),
            Err(StatementError::Unsupported(keyword)) => {
                return exc::raise_with_message(
                    NOT_IMPLEMENTED_ERROR,
                    &format!("ast.parse() does not support '{keyword}' in a function type"),
                )
            }
        }
    }
    let returns = match expression_text(source[arrow + 2..].trim()) {
        Ok(node) => node,
        Err(StatementError::Syntax(message)) => return syntax_error(filename, &message),
        Err(StatementError::Unsupported(keyword)) => {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                &format!("ast.parse() does not support '{keyword}' in a function type"),
            )
        }
    };
    let function_type = build_node(
        "FunctionType",
        &[value::list_new(argtypes), returns],
        &[],
    );
    let node = build_node("Expression", &[function_type], &[]);
    fill_missing_positions(node, 1, 0, 1, 0, 0);
    let source_value = value::str_alloc(source.to_string());
    let roots = heap::root_values(&[node, source_value]);
    value::instance_setattr(node, "_source".to_string(), source_value);
    heap::release_roots(roots);
    node
}

/// A statement form the runtime AST surface cannot build yet.
enum StatementError {
    Syntax(String),
    Unsupported(&'static str),
}

fn module_syntax(message: impl Into<String>) -> StatementError {
    StatementError::Syntax(message.into())
}

// ---------------------------------------------------------------------------
// Source positions
// ---------------------------------------------------------------------------

/// Maps every character index of a logical line to its CPython source
/// position `(lineno, col_offset)`; the final entry is the position just past
/// the last character. `col_offset` counts UTF-8 bytes, like CPython.
fn text_positions(text: &str, line: usize, col: usize) -> Vec<(usize, usize)> {
    let mut positions = Vec::with_capacity(text.chars().count() + 1);
    let mut line = line;
    let mut col = col;
    for ch in text.chars() {
        positions.push((line, col));
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += ch.len_utf8();
        }
    }
    positions.push((line, col));
    positions
}

/// The source `(lineno, col_offset)` of `byte` within a logical line whose
/// first non-whitespace character is at `(base_line, base_col)`.
fn position_in_line(
    text: &str,
    base_line: usize,
    base_col: usize,
    byte: usize,
) -> (usize, usize) {
    let mut line = base_line;
    let mut col = base_col;
    for ch in text[..byte.min(text.len())].chars() {
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += ch.len_utf8();
        }
    }
    (line, col)
}

/// Span of `text` within the current logical line without moving the lookup
/// cursor (used for statement-level constructs that are parsed in their own
/// left-to-right order).
fn text_span(text: &str) -> Option<((usize, usize), (usize, usize))> {
    LINE_CONTEXT.with(|slot| {
        let ctx = slot.borrow();
        let ctx = ctx.as_ref()?;
        let byte = ctx.text.find(text)?;
        let start = ctx.text[..byte].chars().count();
        let count = text.chars().count();
        if start + count >= ctx.positions.len() {
            return None;
        }
        Some((ctx.positions[start], ctx.positions[start + count]))
    })
}

/// Stores the parser's current logical line so free helpers (statement
/// splitters, argument parsers) can map the substrings they parse back to
/// source positions without threading a context through every call.
struct LineContext {
    text: String,
    positions: Vec<(usize, usize)>,
    cursor: Cell<usize>,
}

thread_local! {
    static LINE_CONTEXT: RefCell<Option<LineContext>> = const { RefCell::new(None) };
}

/// Makes `text` (with `positions`) the line substrings are looked up in.
fn set_line_context(text: &str, positions: &[(usize, usize)]) {
    LINE_CONTEXT.with(|slot| {
        *slot.borrow_mut() = Some(LineContext {
            text: text.to_string(),
            positions: positions.to_vec(),
            cursor: Cell::new(0),
        });
    });
}

/// Positions for `text` as a substring of the current logical line, advancing
/// the line's search cursor so repeated identical substrings resolve in order.
fn expression_positions(text: &str) -> Option<Vec<(usize, usize)>> {
    LINE_CONTEXT.with(|slot| {
        let ctx = slot.borrow();
        let ctx = ctx.as_ref()?;
        let from = ctx.cursor.get().min(ctx.text.len());
        let byte = ctx
            .text
            .get(from..)
            .and_then(|rest| rest.find(text))
            .map(|offset| from + offset)
            .or_else(|| ctx.text.find(text))?;
        ctx.cursor.set(byte + text.len());
        let char_start = ctx.text[..byte].chars().count();
        let count = text.chars().count();
        if char_start + count >= ctx.positions.len() {
            return None;
        }
        Some(ctx.positions[char_start..=char_start + count].to_vec())
    })
}

/// Attaches `lineno`/`col_offset`/`end_lineno`/`end_col_offset` to a node.
fn set_node_position(
    node: i64,
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
) {
    let integer = |value: usize| ops::int_result(i64::try_from(value).unwrap_or(i64::MAX));
    value::instance_setattr(node, "lineno".to_string(), integer(line));
    value::instance_setattr(node, "col_offset".to_string(), integer(col));
    value::instance_setattr(node, "end_lineno".to_string(), integer(end_line));
    value::instance_setattr(node, "end_col_offset".to_string(), integer(end_col));
}

/// Whether the node class carries source-position attributes; only these are
/// given positions by the parser's post-pass.
fn carries_positions(base: &str) -> bool {
    matches!(base, "stmt" | "expr" | "pattern" | "excepthandler" | "type_param")
}

/// Gives every position-carrying node a position: parsed nodes keep the
/// precise span recorded by the expression/statement parser, and any node the
/// parser built indirectly inherits its parent's span instead of exposing no
/// `lineno` at all.
fn fill_missing_positions(
    node: i64,
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
    depth: usize,
) {
    if depth > 512 || !is_ast_instance(node) {
        return;
    }
    let Some(name) = node_name(node) else {
        return;
    };
    let Some(spec) = NODE_SPECS.iter().find(|spec| spec.name == name) else {
        return;
    };
    let mut line = line;
    let mut col = col;
    let mut end_line = end_line;
    let mut end_col = end_col;
    let positional = carries_positions(spec.base)
        || matches!(name, "keyword" | "arg" | "alias" | "comprehension");
    if positional {
        if field(node, "lineno") == NONE {
            set_node_position(node, line, col, end_line, end_col);
        } else if let (Some(start_line), Some(start_col), Some(stop_line), Some(stop_col)) = (
            position_value(node, "lineno"),
            position_value(node, "col_offset"),
            position_value(node, "end_lineno"),
            position_value(node, "end_col_offset"),
        ) {
            (line, col, end_line, end_col) = (start_line, start_col, stop_line, stop_col);
        }
    }
    for field_name in spec.fields {
        let child = field(node, *field_name);
        if is_ast_instance(child) {
            fill_missing_positions(child, line, col, end_line, end_col, depth + 1);
        } else if let Some(items) = value::as_list(child) {
            for item in items {
                fill_missing_positions(*item, line, col, end_line, end_col, depth + 1);
            }
        }
    }
}

fn position_value(node: i64, name: &str) -> Option<usize> {
    let raw = value::as_integer(field(node, name))?;
    usize::try_from(raw).ok()
}

thread_local! {
    /// Marker for the scoped GC roots keeping every node built during an
    /// in-flight `ast.parse` alive. Parsed nodes are accumulated in Rust
    /// vectors that the collector cannot scan, so each one is rooted as it is
    /// constructed and released when the parse returns.
    static PARSE_PROTECTION: RefCell<Option<usize>> = const { RefCell::new(None) };
}

struct ParseProtection {
    marker: usize,
    previous: Option<usize>,
}

impl ParseProtection {
    fn enter() -> ParseProtection {
        let marker = heap::root_values(&[]);
        let previous = PARSE_PROTECTION.with(|slot| slot.replace(Some(marker)));
        ParseProtection { marker, previous }
    }
}

impl Drop for ParseProtection {
    fn drop(&mut self) {
        PARSE_PROTECTION.with(|slot| *slot.borrow_mut() = self.previous);
        heap::release_roots(self.marker);
    }
}

/// Keeps a freshly constructed heap value (node or string) alive while the
/// parser still stores it only in a Rust-side vector.
fn protect_parsed_node(value_arg: i64) {
    let active = PARSE_PROTECTION.with(|slot| slot.borrow().is_some());
    if active {
        heap::push_scoped_root(value_arg);
    }
}

/// One logical source line: its indentation width and text with the leading
/// indentation removed. Bracket continuations and multi-line string literals
/// are folded into a single logical line.
struct SourceLine {
    indent: usize,
    /// UTF-8 byte column of the first non-whitespace character.
    col: usize,
    text: String,
    positions: Vec<(usize, usize)>,
    lineno: usize,
    /// The `# type:` payload (after the colon, whitespace-trimmed) when type
    /// comments are collected for this line.
    type_comment: Option<String>,
    /// The `# type: ignore` tag, when this line carries a type ignore.
    type_ignore: Option<String>,
}

/// Parses module source into statements, including indented suites,
/// decorators and the `def`/`class`/`del` statement forms.
struct ModuleParser {
    lines: Vec<SourceLine>,
    index: usize,
    type_ignores: Vec<i64>,
}

impl ModuleParser {
    fn new(source: &str, collect_type_comments: bool) -> ModuleParser {
        let mut lines = Vec::new();
        for (lineno, raw) in logical_lines(source) {
            let indent = indentation_width(&raw);
            let col = raw.len() - raw.trim_start().len();
            let mut text = raw.trim().to_string();
            let mut type_comment = None;
            let mut type_ignore = None;
            // Drop a top-level trailing comment; a `#` inside a string or
            // bracket is part of the logical line.
            if let Some((offset, _)) = top_level_positions(&text)
                .into_iter()
                .find(|(_, ch)| *ch == '#')
            {
                let comment = text[offset + 1..].trim();
                if let Some(rest) = comment.strip_prefix("type:") {
                    let rest = rest.trim_start();
                    if let Some(tag) = rest.strip_prefix("ignore") {
                        if collect_type_comments {
                            type_ignore = Some(tag.to_string());
                        }
                    } else if collect_type_comments {
                        type_comment = Some(rest.to_string());
                    }
                }
                text.truncate(offset);
                text = text.trim_end().to_string();
            }
            if text.is_empty() {
                continue;
            }
            lines.push(SourceLine {
                indent,
                col,
                positions: text_positions(&text, lineno, col),
                text,
                lineno,
                type_comment,
                type_ignore,
            });
        }
        ModuleParser {
            lines,
            index: 0,
            type_ignores: Vec::new(),
        }
    }

    fn parse_module(&mut self) -> Result<Vec<i64>, StatementError> {
        if self.lines.is_empty() {
            return Ok(Vec::new());
        }
        if self.lines[0].indent != 0 {
            return Err(module_syntax("unexpected indent"));
        }
        let body = self.parse_block(0)?;
        if self.index < self.lines.len() {
            return Err(module_syntax("unexpected indent"));
        }
        Ok(body)
    }

    /// Makes the logical line at `index` the context used to resolve the
    /// source positions of the substrings the statement parser hands to the
    /// expression parser.
    fn activate_line(&self, index: usize) {
        if let Some(line) = self.lines.get(index) {
            set_line_context(&line.text, &line.positions);
        }
    }

    fn parse_block(&mut self, indent: usize) -> Result<Vec<i64>, StatementError> {
        let mut body = Vec::new();
        while self.index < self.lines.len() {
            self.activate_line(self.index);
            let line_indent = self.lines[self.index].indent;
            if line_indent < indent {
                break;
            }
            if line_indent > indent {
                return Err(module_syntax("unexpected indent"));
            }
            let mut decorators = Vec::new();
            while self.index < self.lines.len()
                && self.lines[self.index].indent == indent
                && self.lines[self.index].text.starts_with('@')
            {
                self.activate_line(self.index);
                let text = self.lines[self.index].text.clone();
                decorators.push(self.expression(text[1..].trim())?);
                self.index += 1;
            }
            if self.index >= self.lines.len() {
                if decorators.is_empty() {
                    break;
                }
                return Err(module_syntax("expected a def or class after the decorators"));
            }
            if self.lines[self.index].indent != indent {
                return Err(module_syntax("expected a def or class after the decorators"));
            }
            self.activate_line(self.index);
            let text = self.lines[self.index].text.clone();
            let lineno = self.lines[self.index].lineno;
            let col = self.lines[self.index].col;
            let type_comment = self.lines[self.index].type_comment.clone();
            let type_ignore = self.lines[self.index].type_ignore.clone();
            self.index += 1;
            let compound = strip_keyword(&text, "async").is_some()
                || strip_keyword(&text, "def").is_some()
                || strip_keyword(&text, "class").is_some()
                || strip_header_keyword(&text, "if").is_some()
                || strip_header_keyword(&text, "for").is_some()
                || strip_header_keyword(&text, "while").is_some()
                || strip_header_keyword(&text, "with").is_some()
                || strip_header_keyword(&text, "try").is_some()
                || is_match_header(&text);
            if compound {
                let node = self.parse_line(&text, indent, decorators)?;
                let (end_lineno, end_col) = self.last_consumed_position();
                self.attach_line_metadata(
                    node,
                    lineno,
                    col,
                    (end_lineno, end_col),
                    type_comment,
                    type_ignore,
                );
                body.push(node);
            } else if !decorators.is_empty() {
                return Err(module_syntax("expected a def or class after the decorators"));
            } else {
                // A physical line may hold several simple statements.
                for part in split_top_level(&text, ';') {
                    let part = part.trim();
                    if part.is_empty() {
                        continue;
                    }
                    let offset = part.as_ptr() as usize - text.as_ptr() as usize;
                    let (start_line, start_col) = position_in_line(&text, lineno, col, offset);
                    let (end_lineno, end_col) =
                        position_in_line(&text, lineno, col, offset + part.len());
                    let node = self.parse_simple(part)?;
                    self.attach_line_metadata(
                        node,
                        start_line,
                        start_col,
                        (end_lineno, end_col),
                        type_comment.clone(),
                        None,
                    );
                    body.push(node);
                }
                if let Some(ignore) = type_ignore {
                    self.push_type_ignore(lineno, ignore);
                }
            }
        }
        Ok(body)
    }

    /// End position of the last logical line the parser consumed.
    fn last_consumed_position(&self) -> (usize, usize) {
        let index = self.index.saturating_sub(1).min(self.lines.len().saturating_sub(1));
        match self.lines.get(index) {
            Some(line) => line
                .positions
                .last()
                .copied()
                .unwrap_or((line.lineno, line.col)),
            None => (1, 0),
        }
    }

    /// Records the source position (and any type comment/ignore) on a
    /// statement the parser just built.
    fn attach_line_metadata(
        &mut self,
        node: i64,
        lineno: usize,
        col: usize,
        end: (usize, usize),
        type_comment: Option<String>,
        type_ignore: Option<String>,
    ) {
        set_node_position(node, lineno, col, end.0, end.1);
        if let Some(comment) = type_comment {
            let name = node_name(node);
            if matches!(
                name,
                Some(
                    "Assign"
                        | "For"
                        | "AsyncFor"
                        | "With"
                        | "AsyncWith"
                        | "FunctionDef"
                        | "AsyncFunctionDef"
                )
            ) {
                let text = value::str_alloc(comment);
                value::instance_setattr(node, "type_comment".to_string(), text);
            }
        }
        if let Some(tag) = type_ignore {
            self.push_type_ignore(lineno, tag);
        }
    }

    fn push_type_ignore(&mut self, lineno: usize, tag: String) {
        let position = ops::int_result(i64::try_from(lineno).unwrap_or(i64::MAX));
        let tag = value::str_alloc(tag);
        let node = build_node("TypeIgnore", &[position, tag], &[]);
        self.type_ignores.push(node);
    }

    fn parse_line(
        &mut self,
        text: &str,
        indent: usize,
        decorators: Vec<i64>,
    ) -> Result<i64, StatementError> {
        if let Some(rest) = strip_keyword(text, "async") {
            if strip_keyword(rest, "def").is_some() {
                return self.parse_function(rest, indent, decorators, true);
            }
            if strip_keyword(rest, "for").is_some() {
                return self.parse_for(rest, indent, true);
            }
            if strip_keyword(rest, "with").is_some() {
                return self.parse_with(rest, indent, true);
            }
            return Err(StatementError::Unsupported("async"));
        }
        if strip_keyword(text, "def").is_some() {
            return self.parse_function(text, indent, decorators, false);
        }
        if strip_keyword(text, "class").is_some() {
            return self.parse_class(text, indent, decorators);
        }
        if strip_header_keyword(text, "if").is_some() {
            return self.parse_if(text, "if", indent);
        }
        if strip_header_keyword(text, "for").is_some() {
            return self.parse_for(text, indent, false);
        }
        if strip_header_keyword(text, "while").is_some() {
            return self.parse_while(text, indent);
        }
        if strip_header_keyword(text, "with").is_some() {
            return self.parse_with(text, indent, false);
        }
        if strip_header_keyword(text, "try").is_some() {
            return self.parse_try(text, indent);
        }
        if is_match_header(text) {
            return self.parse_match_statement(text, indent);
        }
        self.parse_simple(text)
    }

    fn parse_simple(&mut self, text: &str) -> Result<i64, StatementError> {
        let text = text.trim();
        if text == "pass" {
            return Ok(build_node("Pass", &[], &[]));
        }
        if text == "break" {
            return Ok(build_node("Break", &[], &[]));
        }
        if text == "continue" {
            return Ok(build_node("Continue", &[], &[]));
        }
        if let Some(rest) = strip_statement_keyword(text, "del") {
            return parse_delete(rest);
        }
        if let Some(rest) = strip_statement_keyword(text, "return") {
            let rest = rest.trim();
            let value = if rest.is_empty() {
                NONE
            } else {
                parse_testlist(rest)?
            };
            return Ok(build_node("Return", &[value], &[]));
        }
        if let Some(rest) = strip_statement_keyword(text, "raise") {
            let rest = rest.trim();
            if rest.is_empty() {
                return Ok(build_node("Raise", &[NONE, NONE], &[]));
            }
            if let Some(offset) = top_level_word(rest, "from") {
                let exc = expression_text(rest[..offset].trim())?;
                let cause = expression_text(rest[offset + "from".len()..].trim())?;
                return Ok(build_node("Raise", &[exc, cause], &[]));
            }
            return Ok(build_node("Raise", &[expression_text(rest)?, NONE], &[]));
        }
        if let Some(rest) = strip_statement_keyword(text, "assert") {
            let rest = rest.trim();
            let (test_text, message_text) = match top_level_positions(rest)
                .into_iter()
                .find(|(_, ch)| *ch == ',')
            {
                Some((offset, _)) => (&rest[..offset], Some(rest[offset + 1..].trim())),
                None => (rest, None),
            };
            let test = expression_text(test_text.trim())?;
            let message = match message_text {
                Some(text) if !text.is_empty() => expression_text(text)?,
                _ => NONE,
            };
            return Ok(build_node("Assert", &[test, message], &[]));
        }
        if let Some(rest) = strip_statement_keyword(text, "global") {
            return parse_scope_names(rest, "Global");
        }
        if let Some(rest) = strip_statement_keyword(text, "nonlocal") {
            return parse_scope_names(rest, "Nonlocal");
        }
        if let Some(rest) = strip_statement_keyword(text, "import") {
            return parse_import(rest);
        }
        if let Some(rest) = strip_statement_keyword(text, "from") {
            return parse_import_from(rest);
        }
        if let Some(alias) = parse_type_alias(text)? {
            return Ok(alias);
        }
        if let Some(statement) = parse_assignment(text)? {
            return Ok(statement);
        }
        if let Some(keyword) = statement_keyword(text) {
            if !matches!(keyword, "yield" | "await" | "lambda") {
                return Err(StatementError::Unsupported(keyword));
            }
        }
        // A `yield` expression owns its top-level commas: `yield a, b` is
        // `yield (a, b)`, not a tuple of a yield and `b`.
        if text == "yield" || text.starts_with("yield ") || text.starts_with("yield\t") {
            return Ok(build_node("Expr", &[expression_text(text)?], &[]));
        }
        Ok(build_node("Expr", &[parse_testlist(text)?], &[]))
    }

    fn parse_function(
        &mut self,
        text: &str,
        indent: usize,
        decorators: Vec<i64>,
        is_async: bool,
    ) -> Result<i64, StatementError> {
        let rest = strip_keyword(text, "def")
            .ok_or_else(|| module_syntax("expected 'def' in the function header"))?;
        let (header, suite) = split_header(rest)?;
        let mut cursor = 0usize;
        let name = take_identifier(header, &mut cursor)
            .ok_or_else(|| module_syntax("expected a function name"))?;
        let type_params = parse_type_params_at(header, &mut cursor)?;
        skip_header_ws(header, &mut cursor);
        if !header[cursor..].starts_with('(') {
            return Err(module_syntax("expected '(' in the function header"));
        }
        let close = find_matching_close(header, cursor, '(', ')')
            .ok_or_else(|| module_syntax("unbalanced parentheses in the function header"))?;
        let arguments = parse_arguments(&header[cursor + 1..close])?;
        cursor = close + 1;
        skip_header_ws(header, &mut cursor);
        let mut returns = NONE;
        if header[cursor..].starts_with("->") {
            let annotation = header[cursor + 2..].trim();
            if !annotation.is_empty() {
                returns = expression_text(annotation)?;
            }
        } else if !header[cursor..].trim().is_empty() {
            return Err(module_syntax("unexpected text in the function header"));
        }
        let body = self.parse_suite(suite, indent)?;
        let node_name = if is_async {
            "AsyncFunctionDef"
        } else {
            "FunctionDef"
        };
        Ok(build_node(
            node_name,
            &[
                value::str_alloc(name),
                arguments,
                value::list_new(body),
                value::list_new(decorators),
                returns,
                NONE,
                value::list_new(type_params),
            ],
            &[],
        ))
    }

    fn parse_class(
        &mut self,
        text: &str,
        indent: usize,
        decorators: Vec<i64>,
    ) -> Result<i64, StatementError> {
        let rest = strip_keyword(text, "class")
            .ok_or_else(|| module_syntax("expected 'class' in the class header"))?;
        let (header, suite) = split_header(rest)?;
        let mut cursor = 0usize;
        let name = take_identifier(header, &mut cursor)
            .ok_or_else(|| module_syntax("expected a class name"))?;
        let type_params = parse_type_params_at(header, &mut cursor)?;
        skip_header_ws(header, &mut cursor);
        let mut bases = Vec::new();
        let mut keywords = Vec::new();
        if header[cursor..].starts_with('(') {
            let close = find_matching_close(header, cursor, '(', ')')
                .ok_or_else(|| module_syntax("unbalanced parentheses in the class header"))?;
            for part in split_top_level(&header[cursor + 1..close], ',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                if let Some(value_text) = part.strip_prefix("**") {
                    let keyword_value = expression_text(value_text.trim())?;
                    keywords.push(build_node("keyword", &[NONE, keyword_value], &[]));
                } else if let Some(value_text) = part.strip_prefix('*') {
                    let starred_value = expression_text(value_text.trim())?;
                    let context = operator_instance("Load")
                        .ok_or_else(|| module_syntax("missing ast.Load class"))?;
                    bases.push(build_node("Starred", &[starred_value, context], &[]));
                } else if let Some(offset) = top_level_assign(part) {
                    let keyword_name = part[..offset].trim().to_string();
                    let keyword_value = expression_text(part[offset + 1..].trim())?;
                    keywords.push(build_node(
                        "keyword",
                        &[value::str_alloc(keyword_name), keyword_value],
                        &[],
                    ));
                } else {
                    bases.push(expression_text(part)?);
                }
            }
            cursor = close + 1;
        }
        skip_header_ws(header, &mut cursor);
        if !header[cursor..].trim().is_empty() {
            return Err(module_syntax("unexpected text in the class header"));
        }
        let body = self.parse_suite(suite, indent)?;
        Ok(build_node(
            "ClassDef",
            &[
                value::str_alloc(name),
                value::list_new(bases),
                value::list_new(keywords),
                value::list_new(body),
                value::list_new(decorators),
                value::list_new(type_params),
            ],
            &[],
        ))
    }

    /// Parses the suite after a compound statement's `:`: either the simple
    /// statements on the same line or the following indented block.
    fn parse_suite(&mut self, suite: &str, indent: usize) -> Result<Vec<i64>, StatementError> {
        let suite = suite.trim();
        if !suite.is_empty() {
            let mut body = Vec::new();
            for part in split_top_level(suite, ';') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let span = text_span(part);
                let node = self.parse_simple(part)?;
                if let Some((start, end)) = span {
                    self.attach_line_metadata(
                        node, start.0, start.1, (end.0, end.1), None, None,
                    );
                }
                body.push(node);
            }
            return Ok(body);
        }
        let Some(line) = self.lines.get(self.index) else {
            return Err(module_syntax("expected an indented block"));
        };
        if line.indent <= indent {
            return Err(module_syntax("expected an indented block"));
        }
        let child_indent = line.indent;
        self.parse_block(child_indent)
    }

    fn expression(&self, text: &str) -> Result<i64, StatementError> {
        expression_text(text)
    }

    /// Whether the line at `index` is `keyword ...` at exactly `indent`.
    fn line_starts_with(&self, indent: usize, keyword: &str) -> bool {
        self.lines
            .get(self.index)
            .is_some_and(|line| line.indent == indent && strip_header_keyword(&line.text, keyword).is_some())
    }

    fn take_line(&mut self) -> Option<String> {
        let index = self.index;
        let text = self.lines.get(index)?.text.clone();
        self.index += 1;
        self.activate_line(index);
        Some(text)
    }

    /// Parses an `if`/`elif` branch and the `elif`/`else` chain that follows it.
    fn parse_if(
        &mut self,
        text: &str,
        keyword: &str,
        indent: usize,
    ) -> Result<i64, StatementError> {
        let rest = strip_header_keyword(text, keyword)
            .ok_or_else(|| module_syntax("expected an 'if' header"))?;
        let (header, suite) = split_header(rest)?;
        let test = self.expression(header.trim())?;
        let body = self.parse_suite(suite, indent)?;
        let mut orelse = Vec::new();
        if self.line_starts_with(indent, "elif") {
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected an 'elif' header"))?;
            orelse.push(self.parse_if(&next, "elif", indent)?);
        } else if self.line_starts_with(indent, "else") {
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let rest = strip_header_keyword(&next, "else")
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let (_header, suite) = split_header(rest)?;
            orelse = self.parse_suite(suite, indent)?;
        }
        Ok(build_node(
            "If",
            &[test, value::list_new(body), value::list_new(orelse)],
            &[],
        ))
    }

    fn parse_for(
        &mut self,
        text: &str,
        indent: usize,
        is_async: bool,
    ) -> Result<i64, StatementError> {
        let rest = strip_header_keyword(text, "for")
            .ok_or_else(|| module_syntax("expected a 'for' header"))?;
        let (header, suite) = split_header(rest)?;
        let offset = top_level_word(header, "in")
            .ok_or_else(|| module_syntax("expected 'in' in the 'for' header"))?;
        let target = parse_testlist(header[..offset].trim())?;
        let context = operator_instance("Store")
            .ok_or_else(|| module_syntax("missing ast.Store class"))?;
        set_context(target, context);
        let iter = self.expression(header[offset + 2..].trim())?;
        let body = self.parse_suite(suite, indent)?;
        let mut orelse = Vec::new();
        if self.line_starts_with(indent, "else") {
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let rest = strip_header_keyword(&next, "else")
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let (_header, suite) = split_header(rest)?;
            orelse = self.parse_suite(suite, indent)?;
        }
        let name = if is_async { "AsyncFor" } else { "For" };
        Ok(build_node(
            name,
            &[
                target,
                iter,
                value::list_new(body),
                value::list_new(orelse),
                NONE,
            ],
            &[],
        ))
    }

    fn parse_while(&mut self, text: &str, indent: usize) -> Result<i64, StatementError> {
        let rest = strip_header_keyword(text, "while")
            .ok_or_else(|| module_syntax("expected a 'while' header"))?;
        let (header, suite) = split_header(rest)?;
        let test = self.expression(header.trim())?;
        let body = self.parse_suite(suite, indent)?;
        let mut orelse = Vec::new();
        if self.line_starts_with(indent, "else") {
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let rest = strip_header_keyword(&next, "else")
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let (_header, suite) = split_header(rest)?;
            orelse = self.parse_suite(suite, indent)?;
        }
        Ok(build_node(
            "While",
            &[test, value::list_new(body), value::list_new(orelse)],
            &[],
        ))
    }

    fn parse_with(
        &mut self,
        text: &str,
        indent: usize,
        is_async: bool,
    ) -> Result<i64, StatementError> {
        let rest = strip_header_keyword(text, "with")
            .ok_or_else(|| module_syntax("expected a 'with' header"))?;
        let (header, suite) = split_header(rest)?;
        let mut items = Vec::new();
        for part in split_top_level(header, ',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (context_text, optional_text) = match top_level_word(part, "as") {
                Some(offset) => (&part[..offset], Some(part[offset + 2..].trim())),
                None => (part, None),
            };
            let context_expr = self.expression(context_text.trim())?;
            let optional_vars = match optional_text {
                Some(text) if !text.is_empty() => {
                    let target = self.expression(text)?;
                    let context = operator_instance("Store")
                        .ok_or_else(|| module_syntax("missing ast.Store class"))?;
                    set_context(target, context);
                    target
                }
                _ => NONE,
            };
            items.push(build_node("withitem", &[context_expr, optional_vars], &[]));
        }
        let body = self.parse_suite(suite, indent)?;
        let name = if is_async { "AsyncWith" } else { "With" };
        Ok(build_node(
            name,
            &[value::list_new(items), value::list_new(body), NONE],
            &[],
        ))
    }

    fn parse_try(&mut self, text: &str, indent: usize) -> Result<i64, StatementError> {
        let rest = strip_header_keyword(text, "try")
            .ok_or_else(|| module_syntax("expected a 'try' statement"))?;
        let (_header, suite) = split_header(rest)?;
        let body = self.parse_suite(suite, indent)?;
        let mut handlers = Vec::new();
        let mut is_star = false;
        loop {
            let except_keyword = if self.line_starts_with(indent, "except*") {
                is_star = true;
                "except*"
            } else if self.line_starts_with(indent, "except") {
                "except"
            } else {
                break;
            };
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected an 'except' header"))?;
            let rest = strip_header_keyword(&next, except_keyword)
                .ok_or_else(|| module_syntax("expected an 'except' header"))?;
            let (header, suite) = split_header(rest)?;
            let header = header.trim();
            let (type_text, name_text) = match top_level_word(header, "as") {
                Some(offset) => (
                    Some(header[..offset].trim()),
                    Some(header[offset + 2..].trim()),
                ),
                None => (if header.is_empty() { None } else { Some(header) }, None),
            };
            let exception = match type_text {
                Some(text) if !text.is_empty() => self.expression(text)?,
                _ => NONE,
            };
            let bound = match name_text {
                Some(text) if !text.is_empty() => value::str_alloc(text.to_string()),
                _ => NONE,
            };
            let handler_body = self.parse_suite(suite, indent)?;
            handlers.push(build_node(
                "ExceptHandler",
                &[exception, bound, value::list_new(handler_body)],
                &[],
            ));
        }
        let mut orelse = Vec::new();
        if self.line_starts_with(indent, "else") {
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let rest = strip_header_keyword(&next, "else")
                .ok_or_else(|| module_syntax("expected an 'else' header"))?;
            let (_header, suite) = split_header(rest)?;
            orelse = self.parse_suite(suite, indent)?;
        }
        let mut finalbody = Vec::new();
        if self.line_starts_with(indent, "finally") {
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected a 'finally' header"))?;
            let rest = strip_header_keyword(&next, "finally")
                .ok_or_else(|| module_syntax("expected a 'finally' header"))?;
            let (_header, suite) = split_header(rest)?;
            finalbody = self.parse_suite(suite, indent)?;
        }
        let name = if is_star { "TryStar" } else { "Try" };
        Ok(build_node(
            name,
            &[
                value::list_new(body),
                value::list_new(handlers),
                value::list_new(orelse),
                value::list_new(finalbody),
            ],
            &[],
        ))
    }

    /// Parses a `match` statement and its indented `case` block.
    fn parse_match_statement(
        &mut self,
        text: &str,
        indent: usize,
    ) -> Result<i64, StatementError> {
        let rest = strip_header_keyword(text, "match")
            .ok_or_else(|| module_syntax("expected a 'match' header"))?;
        let (header, suite) = split_header(rest)?;
        if !suite.trim().is_empty() {
            return Err(module_syntax("expected an indented case block"));
        }
        let subject = self.expression(header.trim())?;
        let Some(line) = self.lines.get(self.index) else {
            return Err(module_syntax("expected a 'case' block"));
        };
        if line.indent <= indent {
            return Err(module_syntax("expected a 'case' block"));
        }
        let case_indent = line.indent;
        let mut cases = Vec::new();
        while self.index < self.lines.len() {
            let line_indent = self.lines[self.index].indent;
            if line_indent < case_indent {
                break;
            }
            if line_indent > case_indent {
                return Err(module_syntax("unexpected indent in a 'case' block"));
            }
            if strip_header_keyword(&self.lines[self.index].text, "case").is_none() {
                return Err(module_syntax("expected a 'case' header"));
            }
            let next = self
                .take_line()
                .ok_or_else(|| module_syntax("expected a 'case' header"))?;
            let rest = strip_header_keyword(&next, "case")
                .ok_or_else(|| module_syntax("expected a 'case' header"))?;
            let (header, suite) = split_header(rest)?;
            let header = header.trim();
            let (pattern_text, guard_text) = match top_level_word(header, "if") {
                Some(offset) => (header[..offset].trim(), Some(header[offset + 2..].trim())),
                None => (header, None),
            };
            if pattern_text.is_empty() {
                return Err(module_syntax("expected a pattern after 'case'"));
            }
            let pattern = parse_pattern(pattern_text)?;
            let guard = match guard_text {
                Some(text) if !text.is_empty() => self.expression(text)?,
                _ => NONE,
            };
            let body = self.parse_suite(suite, case_indent)?;
            cases.push(build_node(
                "match_case",
                &[pattern, guard, value::list_new(body)],
                &[],
            ));
        }
        if cases.is_empty() {
            return Err(module_syntax("expected a 'case' block"));
        }
        Ok(build_node(
            "Match",
            &[subject, value::list_new(cases)],
            &[],
        ))
    }
}

/// Builds a `del` statement from the targets that follow the keyword.
fn parse_delete(text: &str) -> Result<i64, StatementError> {
    let mut targets = Vec::new();
    for part in split_top_level(text, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let target = expression_text(part)?;
        let context =
            operator_instance("Del").ok_or_else(|| module_syntax("missing ast.Del class"))?;
        set_context(target, context);
        targets.push(target);
    }
    if targets.is_empty() {
        return Err(module_syntax("expected a target after 'del'"));
    }
    Ok(build_node("Delete", &[value::list_new(targets)], &[]))
}

/// Whether `text` is a dotted name (`a`, `a.b.c`) usable as a class pattern.
fn is_dotted_name(text: &str) -> bool {
    !text.is_empty() && text.split('.').all(is_pattern_identifier)
}

/// Whether `text` is a non-keyword Python identifier.
fn is_pattern_identifier(text: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise",
        "return", "try", "while", "with", "yield", "match", "case",
    ];
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '_' || first.is_alphabetic()) {
        return false;
    }
    if !chars.all(|ch| ch == '_' || ch.is_alphanumeric()) {
        return false;
    }
    !KEYWORDS.contains(&text)
}

fn pattern_has_top_level(text: &str, target: char) -> bool {
    top_level_positions(text)
        .into_iter()
        .any(|(_, ch)| ch == target)
}

/// Parses one CPython structural pattern (`case <pattern>:`).
fn parse_pattern(text: &str) -> Result<i64, StatementError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(module_syntax("expected a pattern"));
    }
    // `pattern as name` binds tighter than `|`.
    if let Some(offset) = top_level_word(text, "as") {
        let inner = text[..offset].trim();
        let name = text[offset + 2..].trim();
        if !inner.is_empty() && is_pattern_identifier(name) {
            let pattern = parse_pattern(inner)?;
            let name = value::str_alloc(name.to_string());
            return Ok(build_node("MatchAs", &[pattern, name], &[]));
        }
    }
    if pattern_has_top_level(text, '|') {
        let mut patterns = Vec::new();
        for part in split_top_level(text, '|') {
            let part = part.trim();
            if part.is_empty() {
                return Err(module_syntax("expected a pattern between '|'"));
            }
            patterns.push(parse_pattern(part)?);
        }
        return Ok(build_node("MatchOr", &[value::list_new(patterns)], &[]));
    }
    if text.starts_with('{') && text.ends_with('}') {
        return parse_mapping_pattern(&text[1..text.len() - 1]);
    }
    if text.starts_with('[') && text.ends_with(']') {
        return parse_sequence_pattern(&text[1..text.len() - 1]);
    }
    if text.starts_with('(') && text.ends_with(')') {
        if let Some(close) = find_matching_close(text, 0, '(', ')') {
            if close + 1 == text.len() {
                let inner = text[1..text.len() - 1].trim();
                if pattern_has_top_level(inner, ',') {
                    return parse_sequence_pattern(inner);
                }
                return parse_pattern(inner);
            }
        }
    }
    if let Some(rest) = text.strip_prefix('*') {
        let name = rest.trim();
        let name_value = if name == "_" {
            NONE
        } else if is_pattern_identifier(name) {
            value::str_alloc(name.to_string())
        } else {
            return Err(module_syntax("expected a name after '*' in a pattern"));
        };
        return Ok(build_node("MatchStar", &[name_value], &[]));
    }
    // Class pattern: a dotted name followed by an argument list ending the
    // pattern text.
    if let Some(open) = text.find('(') {
        if let Some(close) = find_matching_close(text, open, '(', ')') {
            if close + 1 == text.len() {
                let class_text = text[..open].trim();
                if is_dotted_name(class_text) {
                    let class = expression_text(class_text)?;
                    let (patterns, attrs, kwd_patterns) =
                        parse_class_pattern_arguments(&text[open + 1..close])?;
                    return Ok(build_node(
                        "MatchClass",
                        &[
                            class,
                            value::list_new(patterns),
                            value::list_new(attrs),
                            value::list_new(kwd_patterns),
                        ],
                        &[],
                    ));
                }
            }
        }
    }
    if pattern_has_top_level(text, ',') {
        return parse_sequence_pattern(text);
    }
    match text {
        "_" => Ok(build_node("MatchAs", &[NONE, NONE], &[])),
        "True" => Ok(build_node("MatchSingleton", &[TRUE], &[])),
        "False" => Ok(build_node("MatchSingleton", &[FALSE], &[])),
        "None" => Ok(build_node("MatchSingleton", &[NONE], &[])),
        _ if is_pattern_identifier(text) => {
            let name = value::str_alloc(text.to_string());
            Ok(build_node("MatchAs", &[NONE, name], &[]))
        }
        _ => {
            let value_node = expression_text(text)?;
            Ok(build_node("MatchValue", &[value_node], &[]))
        }
    }
}

fn parse_sequence_pattern(inner: &str) -> Result<i64, StatementError> {
    let mut patterns = Vec::new();
    for part in split_top_level(inner, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        patterns.push(parse_pattern(part)?);
    }
    Ok(build_node(
        "MatchSequence",
        &[value::list_new(patterns)],
        &[],
    ))
}

fn parse_mapping_pattern(inner: &str) -> Result<i64, StatementError> {
    let mut keys = Vec::new();
    let mut patterns = Vec::new();
    let mut rest = NONE;
    for part in split_top_level(inner, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(rest_text) = part.strip_prefix("**") {
            let name = rest_text.trim();
            if name != "_" {
                if !is_pattern_identifier(name) {
                    return Err(module_syntax("expected a name after '**' in a pattern"));
                }
                rest = value::str_alloc(name.to_string());
            }
            continue;
        }
        let Some(offset) = top_level_positions(part)
            .into_iter()
            .find(|(_, ch)| *ch == ':')
            .map(|(offset, _)| offset)
        else {
            return Err(module_syntax("expected ':' in a mapping pattern"));
        };
        keys.push(expression_text(part[..offset].trim())?);
        patterns.push(parse_pattern(part[offset + 1..].trim())?);
    }
    Ok(build_node(
        "MatchMapping",
        &[
            value::list_new(keys),
            value::list_new(patterns),
            rest,
        ],
        &[],
    ))
}

type ClassPatternArguments = (Vec<i64>, Vec<i64>, Vec<i64>);

fn parse_class_pattern_arguments(inner: &str) -> Result<ClassPatternArguments, StatementError> {
    let mut patterns = Vec::new();
    let mut attrs = Vec::new();
    let mut kwd_patterns = Vec::new();
    for part in split_top_level(inner, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(offset) = top_level_assign(part) {
            let name = part[..offset].trim();
            if is_pattern_identifier(name) {
                let attr = value::str_alloc(name.to_string());
                // The attribute name lives in a Rust vector until the
                // MatchClass node is built; keep it alive across collections.
                protect_parsed_node(attr);
                attrs.push(attr);
                kwd_patterns.push(parse_pattern(part[offset + 1..].trim())?);
                continue;
            }
        }
        patterns.push(parse_pattern(part)?);
    }
    Ok((patterns, attrs, kwd_patterns))
}

/// Assigns a context (`Del`, `Store`) to a deletion/assignment target and the
/// targets nested in it.
fn set_context(node: i64, context: i64) {
    match node_name(node) {
        Some("Name" | "Attribute" | "Subscript") => {
            value::instance_setattr(node, "ctx".to_string(), context);
        }
        Some("Tuple" | "List") => {
            if let Some(items) = value::as_list(field(node, "elts")) {
                for item in items {
                    set_context(*item, context);
                }
            }
        }
        Some("Starred") => set_context(field(node, "value"), context),
        _ => {}
    }
}

fn expression_text(text: &str) -> Result<i64, StatementError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(module_syntax("expected an expression"));
    }
    let mut parser = match expression_positions(text) {
        Some(positions) => ExprParser::with_positions(text, positions),
        None => ExprParser::new(text),
    };
    parser.parse_eval().map_err(StatementError::Syntax)
}

/// Splits module source into logical lines, folding bracket continuations and
/// multi-line string literals into the line where they started.
fn logical_lines(source: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = source.chars().collect();
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut triple = false;
    let mut escaped = false;
    let mut index = 0usize;
    let mut line_no = 1usize;
    let mut start_line = 1usize;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            current.push(ch);
            if escaped {
                escaped = false;
                index += 1;
            } else if ch == '\\' {
                escaped = true;
                index += 1;
            } else if triple {
                if ch == active
                    && chars.get(index + 1) == Some(&active)
                    && chars.get(index + 2) == Some(&active)
                {
                    current.push(chars[index + 1]);
                    current.push(chars[index + 2]);
                    quote = None;
                    triple = false;
                    index += 3;
                } else {
                    if ch == '\n' {
                        line_no += 1;
                    }
                    index += 1;
                }
            } else {
                if ch == active {
                    quote = None;
                }
                if ch == '\n' {
                    line_no += 1;
                }
                index += 1;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                let is_triple =
                    chars.get(index + 1) == Some(&ch) && chars.get(index + 2) == Some(&ch);
                current.push(ch);
                if is_triple {
                    current.push(chars[index + 1]);
                    current.push(chars[index + 2]);
                    triple = true;
                    quote = Some(ch);
                    index += 3;
                } else {
                    triple = false;
                    quote = Some(ch);
                    index += 1;
                }
            }
            '(' | '[' | '{' => {
                depth += 1;
                current.push(ch);
                index += 1;
            }
            ')' | ']' | '}' => {
                depth = (depth - 1).max(0);
                current.push(ch);
                index += 1;
            }
            '#' => {
                // A comment runs to the end of the physical line; quotes in it
                // must not open a string literal.
                while index < chars.len() && chars[index] != '\n' {
                    current.push(chars[index]);
                    index += 1;
                }
            }
            '\\' if chars.get(index + 1) == Some(&'\n') => {
                // An explicit line continuation joins the physical lines.
                line_no += 1;
                index += 2;
            }
            '\n' if depth == 0 => {
                lines.push((start_line, std::mem::take(&mut current)));
                line_no += 1;
                start_line = line_no;
                index += 1;
            }
            '\n' => {
                current.push(ch);
                line_no += 1;
                index += 1;
            }
            _ => {
                current.push(ch);
                index += 1;
            }
        }
    }
    lines.push((start_line, current));
    lines
}

fn indentation_width(line: &str) -> usize {
    let mut width = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => width += 1,
            '\t' => width = (width / 8 + 1) * 8,
            '\u{c}' => width = 0,
            _ => break,
        }
    }
    width
}

fn skip_header_ws(text: &str, cursor: &mut usize) {
    while let Some(ch) = text[*cursor..].chars().next() {
        if ch.is_whitespace() {
            *cursor += ch.len_utf8();
        } else {
            break;
        }
    }
}

fn take_identifier(text: &str, cursor: &mut usize) -> Option<String> {
    let start = *cursor;
    while let Some(ch) = text[*cursor..].chars().next() {
        if ch == '_' || ch.is_alphanumeric() {
            *cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    if *cursor == start {
        None
    } else {
        Some(text[start..*cursor].to_string())
    }
}

/// Strips a leading keyword, requiring whitespace (or end of text) after it.
fn strip_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(keyword)?;
    if rest.is_empty() {
        return Some(rest);
    }
    if rest.starts_with(|ch: char| ch.is_whitespace()) {
        Some(rest.trim_start())
    } else {
        None
    }
}

/// Like [`strip_keyword`], but also accepts punctuation directly after the
/// keyword (`return(x)`, `del(x)`, `assert(x)`).
fn strip_statement_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(keyword)?;
    match rest.chars().next() {
        None => Some(""),
        Some(ch) if ch.is_alphanumeric() || ch == '_' => None,
        _ => Some(rest.trim_start()),
    }
}

/// Like [`strip_keyword`], but also accepts a keyword immediately followed by
/// the compound statement's `:` (`try:`, `else:`).
fn strip_header_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(keyword)?;
    if rest.is_empty()
        || rest.starts_with(|ch: char| ch.is_whitespace())
        || rest.starts_with(':')
    {
        Some(rest.trim_start())
    } else {
        None
    }
}

/// Whether `text` starts a `match` statement (a soft keyword: `match = 1`
/// and `match: int = 1` are assignments).
fn is_match_header(text: &str) -> bool {
    let Some(rest) = strip_header_keyword(text, "match") else {
        return false;
    };
    if rest.is_empty() || rest.starts_with(':') {
        return false;
    }
    top_level_positions(text).into_iter().any(|(_, ch)| ch == ':')
}

/// Splits a compound statement header at its top-level `:`.
fn split_header(text: &str) -> Result<(&str, &str), StatementError> {
    let Some(offset) = top_level_positions(text)
        .into_iter()
        .find(|(_, ch)| *ch == ':')
        .map(|(offset, _)| offset)
    else {
        return Err(module_syntax("expected ':' in the compound statement header"));
    };
    Ok((&text[..offset], &text[offset + 1..]))
}

/// Byte index of the `(`/`[` opened at `open_index` and its matching closer.
fn find_matching_close(text: &str, open_index: usize, open: char, close: char) -> Option<usize> {
    let chars: Vec<(usize, char)> = text[open_index..]
        .char_indices()
        .map(|(offset, ch)| (open_index + offset, ch))
        .collect();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut triple = false;
    let mut escaped = false;
    let mut index = 0usize;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if triple {
                if ch == active
                    && chars.get(index + 1).map(|(_, item)| *item) == Some(active)
                    && chars.get(index + 2).map(|(_, item)| *item) == Some(active)
                {
                    quote = None;
                    triple = false;
                    index += 3;
                    continue;
                }
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                let is_triple = chars.get(index + 1).map(|(_, item)| *item) == Some(ch)
                    && chars.get(index + 2).map(|(_, item)| *item) == Some(ch);
                triple = is_triple;
                quote = Some(ch);
                index += if is_triple { 3 } else { 1 };
                continue;
            }
            _ if ch == open => depth += 1,
            _ if ch == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// The byte positions of characters outside string literals and bracket
/// nesting (depth zero).
fn top_level_positions(text: &str) -> Vec<(usize, char)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut positions = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut triple = false;
    let mut escaped = false;
    let mut index = 0usize;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if triple {
                if ch == active
                    && chars.get(index + 1).map(|(_, item)| *item) == Some(active)
                    && chars.get(index + 2).map(|(_, item)| *item) == Some(active)
                {
                    quote = None;
                    triple = false;
                    index += 3;
                    continue;
                }
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                let is_triple = chars.get(index + 1).map(|(_, item)| *item) == Some(ch)
                    && chars.get(index + 2).map(|(_, item)| *item) == Some(ch);
                triple = is_triple;
                quote = Some(ch);
                index += if is_triple { 3 } else { 1 };
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = (depth - 1).max(0),
            _ if depth == 0 => positions.push((offset, ch)),
            _ => {}
        }
        index += 1;
    }
    positions
}

/// Splits `text` on every top-level `separator`.
///
/// Commas inside a lambda's parameter list are part of the lambda, not list
/// separators: `x = lambda a, b: a` is one expression, not a tuple.
fn split_top_level(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_lambda = false;
    for (offset, ch) in top_level_positions(text) {
        if !in_lambda && ch == 'l' && text[offset..].starts_with("lambda") {
            let before_is_word = text[..offset]
                .chars()
                .next_back()
                .is_some_and(|item| item == '_' || item.is_alphanumeric());
            let after_is_word = text[offset + "lambda".len()..]
                .chars()
                .next()
                .is_some_and(|item| item == '_' || item.is_alphanumeric());
            if !before_is_word && !after_is_word {
                in_lambda = true;
            }
            continue;
        }
        if in_lambda {
            if ch == ':' {
                in_lambda = false;
            }
            continue;
        }
        if ch == separator {
            parts.push(&text[start..offset]);
            start = offset + ch.len_utf8();
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Byte index of the top-level assignment `=` (not a comparison operator).
fn top_level_assign(text: &str) -> Option<usize> {
    let mut in_lambda = false;
    for (offset, ch) in top_level_positions(text) {
        if !in_lambda && ch == 'l' && text[offset..].starts_with("lambda") {
            let before_is_word = text[..offset]
                .chars()
                .next_back()
                .is_some_and(|item| item == '_' || item.is_alphanumeric());
            let after_is_word = text[offset + "lambda".len()..]
                .chars()
                .next()
                .is_some_and(|item| item == '_' || item.is_alphanumeric());
            if !before_is_word && !after_is_word {
                in_lambda = true;
            }
            continue;
        }
        if in_lambda {
            if ch == ':' {
                in_lambda = false;
            }
            continue;
        }
        if ch != '=' {
            continue;
        }
        let before = text[..offset].chars().next_back();
        let after = text[offset + 1..].chars().next();
        if matches!(before, Some('=' | '!' | '<' | '>')) {
            continue;
        }
        if after == Some('=') {
            continue;
        }
        return Some(offset);
    }
    None
}

/// Byte index of a top-level word (`in`, `as`, `from`, `import`).
fn top_level_word(text: &str, word: &str) -> Option<usize> {
    let first = word.chars().next()?;
    for (offset, ch) in top_level_positions(text) {
        if ch != first || !text[offset..].starts_with(word) {
            continue;
        }
        let before_ok = text[..offset]
            .chars()
            .next_back()
            .is_none_or(|prev| !(prev.is_alphanumeric() || prev == '_'));
        let after = text[offset + word.len()..].chars().next();
        let after_ok = after.is_none_or(|next| !(next.is_alphanumeric() || next == '_'));
        if before_ok && after_ok {
            return Some(offset);
        }
    }
    None
}

/// Parses a comma-separated expression list (a bare tuple, like assignment
/// targets and `return`/`yield` values).
fn parse_testlist(text: &str) -> Result<i64, StatementError> {
    let text = text.trim();
    let parts = split_top_level(text, ',');
    if parts.len() == 1 {
        return expression_text(parts[0]);
    }
    let mut items = Vec::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        items.push(expression_text(part)?);
    }
    let context = operator_instance("Load").ok_or_else(|| module_syntax("missing ast.Load class"))?;
    let node = build_node(
        "Tuple",
        &[value::list_new(items), context],
        &[],
    );
    if let Some((start, end)) = text_span(text) {
        set_node_position(node, start.0, start.1, end.0, end.1);
    }
    Ok(node)
}

/// Parses the names of a `global`/`nonlocal` statement.
fn parse_scope_names(text: &str, node_name: &str) -> Result<i64, StatementError> {
    let mut names = Vec::new();
    for part in split_top_level(text, ',') {
        let part = part.trim();
        if !part.is_empty() {
            let name = value::str_alloc(part.to_string());
            // The string lives in a Rust vector until the statement node is
            // built; keep it alive across collections.
            protect_parsed_node(name);
            names.push(name);
        }
    }
    Ok(build_node(node_name, &[value::list_new(names)], &[]))
}

fn parse_alias(part: &str) -> Result<i64, StatementError> {
    let part = part.trim();
    let (name, asname) = match top_level_word(part, "as") {
        Some(offset) => (
            part[..offset].trim(),
            Some(part[offset + "as".len()..].trim()),
        ),
        None => (part, None),
    };
    if name.is_empty() {
        return Err(module_syntax("expected a module or attribute name"));
    }
    let alias_name = value::str_alloc(name.to_string());
    let alias_asname = match asname {
        Some(text) if !text.is_empty() => value::str_alloc(text.to_string()),
        _ => NONE,
    };
    Ok(build_node("alias", &[alias_name, alias_asname], &[]))
}

fn parse_import(text: &str) -> Result<i64, StatementError> {
    let mut names = Vec::new();
    for part in split_top_level(text, ',') {
        if part.trim().is_empty() {
            continue;
        }
        names.push(parse_alias(part)?);
    }
    if names.is_empty() {
        return Err(module_syntax("expected a module name after 'import'"));
    }
    Ok(build_node("Import", &[value::list_new(names)], &[]))
}

fn parse_import_from(text: &str) -> Result<i64, StatementError> {
    let offset = top_level_word(text, "import")
        .ok_or_else(|| module_syntax("expected 'import' in a 'from' statement"))?;
    let module_part = text[..offset].trim();
    let mut names_part = text[offset + "import".len()..].trim();
    if names_part.starts_with('(') && names_part.ends_with(')') {
        names_part = &names_part[1..names_part.len() - 1];
    }
    let mut module = module_part;
    let mut level = 0i64;
    while let Some(rest) = module.strip_prefix('.') {
        level += 1;
        module = rest;
    }
    let module_value = if module.is_empty() {
        NONE
    } else {
        value::str_alloc(module.to_string())
    };
    let mut names = Vec::new();
    for part in split_top_level(names_part, ',') {
        if part.trim().is_empty() {
            continue;
        }
        names.push(parse_alias(part)?);
    }
    Ok(build_node(
        "ImportFrom",
        &[module_value, value::list_new(names), ops::int_result(level)],
        &[],
    ))
}

/// The top-level `=` offsets that are plain assignments (not comparisons or
/// augmented assignments).
fn plain_assignment_positions(text: &str) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut in_lambda = false;
    for (offset, ch) in top_level_positions(text) {
        if !in_lambda && ch == 'l' && text[offset..].starts_with("lambda") {
            let before_is_word = text[..offset]
                .chars()
                .next_back()
                .is_some_and(|item| item == '_' || item.is_alphanumeric());
            let after_is_word = text[offset + "lambda".len()..]
                .chars()
                .next()
                .is_some_and(|item| item == '_' || item.is_alphanumeric());
            if !before_is_word && !after_is_word {
                in_lambda = true;
            }
            continue;
        }
        if in_lambda {
            if ch == ':' {
                in_lambda = false;
            }
            continue;
        }
        if ch != '=' {
            continue;
        }
        let before = text[..offset].trim_end();
        let Some(previous) = before.chars().next_back() else {
            continue;
        };
        if matches!(previous, '=' | '!' | '<' | '>' | ':') {
            continue;
        }
        if matches!(previous, '+' | '-' | '*' | '/' | '%' | '@' | '&' | '|' | '^') {
            continue;
        }
        // The first `=` of a `==` comparison is not an assignment.
        if text[offset + 1..].starts_with('=') {
            continue;
        }
        positions.push(offset);
    }
    positions
}

/// A top-level augmented assignment: the operator start offset and the
/// CPython operator/node name.
fn top_level_augassign(text: &str) -> Option<(usize, &'static str, &'static str)> {
    for (offset, ch) in top_level_positions(text) {
        if ch != '=' {
            continue;
        }
        let before = text[..offset].trim_end();
        let candidates: [(&str, &str); 12] = [
            ("//", "FloorDiv"),
            ("**", "Pow"),
            (">>", "RShift"),
            ("<<", "LShift"),
            ("@", "MatMult"),
            ("+", "Add"),
            ("-", "Sub"),
            ("*", "Mult"),
            ("/", "Div"),
            ("%", "Mod"),
            ("&", "BitAnd"),
            ("|", "BitOr"),
        ];
        for (symbol, node) in candidates {
            if before.ends_with(symbol) {
                return Some((before.len() - symbol.len(), symbol, node));
            }
        }
        if before.ends_with('^') {
            return Some((before.len() - 1, "^", "BitXor"));
        }
        return None;
    }
    None
}

/// Parses assignment, augmented-assignment and annotated-assignment
/// statements. Returns `None` when `text` is not an assignment.
fn parse_assignment(text: &str) -> Result<Option<i64>, StatementError> {
    if let Some((offset, symbol, operator)) = top_level_augassign(text) {
        let target_text = text[..offset].trim();
        let value_text = text[offset + symbol.len() + 1..].trim();
        let target = expression_text(target_text)?;
        let context = operator_instance("Store")
            .ok_or_else(|| module_syntax("missing ast.Store class"))?;
        set_context(target, context);
        let value = expression_text(value_text)?;
        let op = operator_instance(operator)
            .ok_or_else(|| module_syntax("missing augmented operator class"))?;
        return Ok(Some(build_node(
            "AugAssign",
            &[target, op, value],
            &[],
        )));
    }
    // Annotated assignment: `target: annotation [= value]`.
    if let Some(colon) = top_level_positions(text)
        .into_iter()
        .find(|(_, ch)| *ch == ':')
        .map(|(offset, _)| offset)
    {
        let before_colon = &text[..colon];
        let plain = plain_assignment_positions(text);
        if plain.first().is_none_or(|position| *position > colon) {
            if let Ok(target) = expression_text(before_colon.trim()) {
                if matches!(
                    node_name(target),
                    Some("Name" | "Attribute" | "Subscript")
                ) {
                    let context = operator_instance("Store")
                        .ok_or_else(|| module_syntax("missing ast.Store class"))?;
                    set_context(target, context);
                    let simple = node_name(target) == Some("Name");
                    let rest = &text[colon + 1..];
                    let positions = plain_assignment_positions(rest);
                    let (annotation_text, value_text) = match positions.last() {
                        Some(position) => (&rest[..*position], Some(&rest[position + 1..])),
                        None => (rest, None),
                    };
                    let annotation = expression_text(annotation_text.trim())?;
                    let value = match value_text {
                        Some(text) => expression_text(text.trim())?,
                        None => NONE,
                    };
                    return Ok(Some(build_node(
                        "AnnAssign",
                        &[
                            target,
                            annotation,
                            value,
                            if simple { TRUE } else { FALSE },
                        ],
                        &[],
                    )));
                }
            }
        }
    }
    let positions = plain_assignment_positions(text);
    if positions.is_empty() {
        return Ok(None);
    }
    let mut targets = Vec::new();
    let mut start = 0usize;
    for position in &positions {
        targets.push(parse_testlist(&text[start..*position])?);
        start = *position + 1;
    }
    let value = parse_testlist(&text[start..])?;
    let context =
        operator_instance("Store").ok_or_else(|| module_syntax("missing ast.Store class"))?;
    for target in &targets {
        set_context(*target, context);
    }
    Ok(Some(build_node(
        "Assign",
        &[value::list_new(targets), value, NONE],
        &[],
    )))
}

/// Parses `type Name[params] = value` aliases, returning `None` when the
/// statement is a normal assignment to a variable named `type`.
fn parse_type_alias(text: &str) -> Result<Option<i64>, StatementError> {
    let Some(rest) = strip_statement_keyword(text, "type") else {
        return Ok(None);
    };
    let Some(equals) = plain_assignment_positions(rest).last().copied() else {
        return Ok(None);
    };
    let left = rest[..equals].trim();
    let mut cursor = 0usize;
    let Some(name) = take_identifier(left, &mut cursor) else {
        return Ok(None);
    };
    let type_params = parse_type_params_at(left, &mut cursor)?;
    skip_header_ws(left, &mut cursor);
    if cursor != left.len() {
        return Ok(None);
    }
    let value = parse_testlist(rest[equals + 1..].trim())?;
    let context = operator_instance("Load").ok_or_else(|| module_syntax("missing ast.Load class"))?;
    let name = build_node("Name", &[value::str_alloc(name), context], &[]);
    Ok(Some(build_node(
        "TypeAlias",
        &[name, value::list_new(type_params), value],
        &[],
    )))
}
fn parse_arguments(params: &str) -> Result<i64, StatementError> {
    let mut positional: Vec<i64> = Vec::new();
    let mut positional_defaults: Vec<Option<i64>> = Vec::new();
    let mut posonly_count = 0usize;
    let mut vararg = NONE;
    let mut kwonly = Vec::new();
    let mut kw_defaults = Vec::new();
    let mut kwarg = NONE;
    let mut keyword_only = false;
    for part in split_top_level(params, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if part == "/" {
            posonly_count = positional.len();
            continue;
        }
        if part == "*" {
            keyword_only = true;
            continue;
        }
        if let Some(rest) = part.strip_prefix("**") {
            let (name, annotation) = split_annotation(rest)?;
            kwarg = make_arg(name, annotation);
            keyword_only = true;
            continue;
        }
        if let Some(rest) = part.strip_prefix('*') {
            let (name, annotation) = split_annotation(rest)?;
            vararg = make_arg(name, annotation);
            keyword_only = true;
            continue;
        }
        let (declaration, default) = match top_level_assign(part) {
            Some(offset) => (
                part[..offset].trim(),
                Some(expression_text(part[offset + 1..].trim())?),
            ),
            None => (part, None),
        };
        let (name, annotation) = split_annotation(declaration)?;
        let argument = make_arg(name, annotation);
        if keyword_only {
            kwonly.push(argument);
            kw_defaults.push(default.unwrap_or(NONE));
        } else {
            positional.push(argument);
            positional_defaults.push(default);
        }
    }
    let mut defaults = Vec::new();
    for default in positional_defaults.iter().rev() {
        match default {
            Some(value) => defaults.push(*value),
            None => break,
        }
    }
    defaults.reverse();
    let plain: Vec<i64> = positional[posonly_count.min(positional.len())..].to_vec();
    let posonly: Vec<i64> = positional[..posonly_count.min(positional.len())].to_vec();
    Ok(build_node(
        "arguments",
        &[
            value::list_new(posonly),
            value::list_new(plain),
            vararg,
            value::list_new(kwonly),
            value::list_new(kw_defaults),
            kwarg,
            value::list_new(defaults),
        ],
        &[],
    ))
}

/// Splits a parameter declaration into its name and optional annotation.
fn split_annotation(text: &str) -> Result<(String, i64), StatementError> {
    let text = text.trim();
    let (name, annotation) = match top_level_positions(text)
        .into_iter()
        .find(|(_, ch)| *ch == ':')
    {
        Some((offset, _)) => {
            let annotation_text = text[offset + 1..].trim();
            let annotation = if annotation_text.is_empty() {
                NONE
            } else {
                expression_text(annotation_text)?
            };
            (&text[..offset], annotation)
        }
        None => (text, NONE),
    };
    let name = name.trim();
    let mut cursor = 0usize;
    let Some(identifier) = take_identifier(name, &mut cursor) else {
        return Err(module_syntax("expected a parameter name"));
    };
    if !name[cursor..].trim().is_empty() {
        return Err(module_syntax("invalid parameter declaration"));
    }
    Ok((identifier, annotation))
}

fn make_arg(name: String, annotation: i64) -> i64 {
    build_node(
        "arg",
        &[value::str_alloc(name), annotation, NONE],
        &[],
    )
}

/// Parses a PEP 695 type-parameter list into `TypeVar`/`TypeVarTuple`/
/// `ParamSpec` nodes.
fn parse_type_params(text: &str) -> Result<Vec<i64>, StatementError> {
    let mut params = Vec::new();
    for part in split_top_level(text, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (declaration, default) = match top_level_assign(part) {
            Some(offset) => (
                part[..offset].trim(),
                Some(expression_text(part[offset + 1..].trim())?),
            ),
            None => (part, None),
        };
        let default_value = default.unwrap_or(NONE);
        if let Some(rest) = declaration.strip_prefix("**") {
            let name = rest.trim().to_string();
            params.push(build_node(
                "ParamSpec",
                &[value::str_alloc(name), default_value],
                &[],
            ));
        } else if let Some(rest) = declaration.strip_prefix('*') {
            let name = rest.trim().to_string();
            params.push(build_node(
                "TypeVarTuple",
                &[value::str_alloc(name), default_value],
                &[],
            ));
        } else {
            let (name, bound) = match top_level_positions(declaration)
                .into_iter()
                .find(|(_, ch)| *ch == ':')
            {
                Some((offset, _)) => (
                    declaration[..offset].trim().to_string(),
                    expression_text(declaration[offset + 1..].trim())?,
                ),
                None => (declaration.trim().to_string(), NONE),
            };
            params.push(build_node(
                "TypeVar",
                &[value::str_alloc(name), bound, default_value],
                &[],
            ));
        }
    }
    Ok(params)
}

/// Parses the optional `[...]` type-parameter list at the header cursor.
fn parse_type_params_at(
    text: &str,
    cursor: &mut usize,
) -> Result<Vec<i64>, StatementError> {
    skip_header_ws(text, cursor);
    if !text[*cursor..].starts_with('[') {
        return Ok(Vec::new());
    }
    let close = find_matching_close(text, *cursor, '[', ']')
        .ok_or_else(|| module_syntax("unbalanced type parameter list"))?;
    let params = parse_type_params(&text[*cursor + 1..close])?;
    *cursor = close + 1;
    Ok(params)
=======
fn parse_func_type_source(source: &str, filename: &str) -> i64 {
    match parse_func_type(source) {
        Ok(node) => node,
        Err(message) => syntax_error(filename, &message),
    }
>>>>>>> main
}

/// `mode="func_type"`: `(argtypes) -> returns`.
fn parse_func_type(source: &str) -> Result<i64, String> {
    let chars: Vec<char> = source.chars().collect();
    let mut index = skip_char_spaces(&chars, 0);
    if chars.get(index) != Some(&'(') {
        return Err("expected '('".to_string());
    }
    let close =
        matching_close(&chars, index).ok_or_else(|| "unbalanced parentheses".to_string())?;
    let params = &chars[index + 1..close];
    index = skip_char_spaces(&chars, close + 1);
    if !(chars.get(index) == Some(&'-') && chars.get(index + 1) == Some(&'>')) {
        return Err("expected '->'".to_string());
    }
    let returns_text = char_slice(&chars, index + 2, chars.len());
    if returns_text.trim().is_empty() {
        return Err("expected a return annotation".to_string());
    }
    let mut argtypes = Vec::new();
    let mut seen_star = false;
    let mut seen_double_star = false;
    for (range_start, range_end) in split_top_level_ranges(params, ',') {
        let (start, end) = trim_char_range(params, range_start, range_end);
        if start == end {
            continue;
        }
        let mut position = start;
        while position < end && params[position] == '*' {
            position += 1;
        }
        match position - start {
            0 => {
                if seen_star || seen_double_star {
                    return Err("invalid syntax".to_string());
                }
            }
            1 => {
                if seen_star || seen_double_star {
                    return Err("invalid syntax".to_string());
                }
                seen_star = true;
            }
            2 => {
                if seen_double_star {
                    return Err("invalid syntax".to_string());
                }
                seen_double_star = true;
            }
            _ => return Err("invalid syntax".to_string()),
        }
        let text = char_slice(params, position, end);
        if text.trim().is_empty() {
            return Err("invalid syntax".to_string());
        }
        let mut parser = ExprParser::new_with_version(text.trim(), DEFAULT_FEATURE_MINOR);
        argtypes.push(parser.parse_eval()?);
    }
    let mut parser = ExprParser::new_with_version(returns_text.trim(), DEFAULT_FEATURE_MINOR);
    let returns = parser.parse_eval()?;
    Ok(build_node(
        "FunctionType",
        &[value::list_new(argtypes), returns],
        &[],
    ))
}

/// Parses the statement subset into native AST nodes.
struct StatementParser<'a> {
    lines: &'a [LogicalLine],
    index: usize,
    version: u16,
    type_comments: bool,
    type_ignores: Vec<i64>,
}

impl<'a> StatementParser<'a> {
    fn parse_module(&mut self) -> Result<(Vec<i64>, Vec<i64>), ParseFailure> {
        let body = self.parse_block(0)?;
        if self.type_comments {
            self.collect_type_ignores();
        }
        Ok((body, std::mem::take(&mut self.type_ignores)))
    }

    fn collect_type_ignores(&mut self) {
        let mut ignores = Vec::new();
        for line in self.lines {
            for part in &line.parts {
                let Some(comment) = &part.comment else {
                    continue;
                };
                let Some((true, tag)) = split_type_comment(&comment.text) else {
                    continue;
                };
                let lineno = ops::int_result(part.number as i64);
                let tag = value::str_alloc(tag.to_string());
                ignores.push(build_node("TypeIgnore", &[lineno, tag], &[]));
            }
        }
        self.type_ignores = ignores;
    }

    fn parse_block(&mut self, indent: usize) -> Result<Vec<i64>, ParseFailure> {
        let mut body = Vec::new();
        loop {
            while self.index < self.lines.len() && self.lines[self.index].trimmed().is_empty() {
                self.index += 1;
            }
            let Some(line) = self.lines.get(self.index) else {
                break;
            };
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return Err(ParseFailure::Syntax("unexpected indent".to_string()));
            }
            body.push(self.parse_statement(indent)?);
        }
        Ok(body)
    }

    fn parse_suite(&mut self, indent: usize) -> Result<Vec<i64>, ParseFailure> {
        while self.index < self.lines.len() && self.lines[self.index].trimmed().is_empty() {
            self.index += 1;
        }
        let body_indent = match self.lines.get(self.index) {
            Some(line) if line.indent > indent => line.indent,
            _ => {
                return Err(ParseFailure::Syntax(
                    "expected an indented block".to_string(),
                ))
            }
        };
        self.parse_block(body_indent)
    }

    fn parse_expression(&self, source: &str) -> Result<i64, ParseFailure> {
        let mut parser = ExprParser::new_with_version(source, self.version);
        parser.parse_eval().map_err(ParseFailure::Syntax)
    }

    fn current_last_comment(&self) -> Option<String> {
        self.lines
            .get(self.index)
            .and_then(LogicalLine::last_comment)
            .map(str::to_string)
    }

    fn take_type_comment(&self, comment: Option<&str>) -> i64 {
        if !self.type_comments {
            return NONE;
        }
        match comment.and_then(split_type_comment) {
            Some((false, text)) => value::str_alloc(text.to_string()),
            _ => NONE,
        }
    }

    fn reject_type_comment(&self, comment: Option<&str>) -> Result<(), ParseFailure> {
        if !self.type_comments {
            return Ok(());
        }
        if matches!(comment.and_then(split_type_comment), Some((false, _))) {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        Ok(())
    }

    fn parse_statement(&mut self, indent: usize) -> Result<i64, ParseFailure> {
        let code = self.lines[self.index].trimmed().to_string();
        let word = first_word(&code);
        match word {
            "pass" | "break" | "continue" => {
                let comment = self.current_last_comment();
                self.reject_type_comment(comment.as_deref())?;
                self.index += 1;
                let node_name = match word {
                    "pass" => "Pass",
                    "break" => "Break",
                    _ => "Continue",
                };
                Ok(build_node(node_name, &[], &[]))
            }
            "return" => self.parse_return(),
            "def" => self.parse_function(indent, false),
            "async" => match first_word(code["async".len()..].trim()) {
                "def" => self.parse_function(indent, true),
                "for" => self.parse_for(indent, true),
                "with" => self.parse_with(indent, true),
                _ => Err(ParseFailure::Syntax("invalid syntax".to_string())),
            },
            "for" => self.parse_for(indent, false),
            "with" => self.parse_with(indent, false),
            "while" => self.parse_while(indent),
            "try" => self.parse_try(indent),
            other => match unsupported_keyword(other) {
                Some(keyword) => Err(ParseFailure::Unsupported(keyword)),
                None => self.parse_simple_statement(),
            },
        }
    }

    fn parse_return(&mut self) -> Result<i64, ParseFailure> {
        let code = self.lines[self.index].trimmed().to_string();
        let comment = self.current_last_comment();
        self.reject_type_comment(comment.as_deref())?;
        let rest = code["return".len()..].trim();
        let expression = if rest.is_empty() {
            NONE
        } else {
            self.parse_expression(rest)?
        };
        self.index += 1;
        Ok(build_node("Return", &[expression], &[]))
    }

    fn parse_simple_statement(&mut self) -> Result<i64, ParseFailure> {
        let code = self.lines[self.index].trimmed().to_string();
        let chars: Vec<char> = code.chars().collect();
        let comment = self.current_last_comment();
        if let Some((position, operator, operator_length)) = find_augassign(&chars) {
            self.reject_type_comment(comment.as_deref())?;
            let target_text = char_slice(&chars, 0, position);
            let value_text = char_slice(&chars, position + operator_length, chars.len());
            let target = self.parse_expression(target_text.trim())?;
            let expression = self.parse_expression(value_text.trim())?;
            let op = operator_instance(operator)
                .ok_or_else(|| ParseFailure::Syntax(format!("missing ast.{operator} class")))?;
            self.index += 1;
            return Ok(build_node("AugAssign", &[target, op, expression], &[]));
        }
        let equals = find_assignment_equals(&chars);
        if !equals.is_empty() {
            let type_comment = self.take_type_comment(comment.as_deref());
            let mut segments = Vec::new();
            let mut start = 0usize;
            for position in &equals {
                segments.push(char_slice(&chars, start, *position));
                start = *position + 1;
            }
            segments.push(char_slice(&chars, start, chars.len()));
            let value_text = segments.pop().unwrap_or_default();
            let mut targets = Vec::new();
            for segment in segments {
                targets.push(self.parse_expression(segment.trim())?);
            }
            let expression = self.parse_expression(value_text.trim())?;
            self.index += 1;
            return Ok(build_node(
                "Assign",
                &[value::list_new(targets), expression, type_comment],
                &[],
            ));
        }
        self.reject_type_comment(comment.as_deref())?;
        let expression = self.parse_expression(&code)?;
        self.index += 1;
        Ok(build_node("Expr", &[expression], &[]))
    }

    fn parse_function(&mut self, indent: usize, is_async: bool) -> Result<i64, ParseFailure> {
        if is_async && self.version < 5 {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let line = &self.lines[self.index];
        let code: Vec<char> = line.trimmed().chars().collect();
        let prefix_length = if is_async {
            "async def".chars().count()
        } else {
            "def".chars().count()
        };
        let mut position = skip_char_spaces(&code, prefix_length);
        let name_start = position;
        while position < code.len() && is_identifier_char(code[position]) {
            position += 1;
        }
        if position == name_start {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let name = char_slice(&code, name_start, position);
        position = skip_char_spaces(&code, position);
        if code.get(position) != Some(&'(') {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let open = position;
        let close = matching_close(&code, open)
            .ok_or_else(|| ParseFailure::Syntax("invalid syntax".to_string()))?;
        let header_end = code
            .iter()
            .rposition(|ch| !ch.is_whitespace())
            .ok_or_else(|| ParseFailure::Syntax("invalid syntax".to_string()))?;
        if code[header_end] != ':' {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let after_params = skip_char_spaces(&code, close + 1);
        let returns = if after_params + 1 < header_end
            && code[after_params] == '-'
            && code[after_params + 1] == '>'
        {
            let annotation = char_slice(&code, after_params + 2, header_end);
            Some(self.parse_expression(annotation.trim())?)
        } else if after_params != header_end {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        } else {
            None
        };
        let arguments = self.parse_parameters(&code, open + 1, close, line)?;
        let mut type_comment = self.take_type_comment(line.last_comment());
        self.index += 1;
        if self.type_comments {
            let body_type_comment = self
                .lines
                .get(self.index)
                .filter(|next| next.indent > indent && next.trimmed().is_empty())
                .and_then(LogicalLine::last_comment)
                .and_then(|comment| match split_type_comment(comment) {
                    Some((false, text)) => Some(text.to_string()),
                    _ => None,
                });
            if let Some(text) = body_type_comment {
                if type_comment != NONE {
                    return Err(ParseFailure::Message(
                        "Cannot have two type comments on def".to_string(),
                    ));
                }
                type_comment = value::str_alloc(text);
                self.index += 1;
            }
        }
        let body = self.parse_suite(indent)?;
        let node_name = if is_async {
            "AsyncFunctionDef"
        } else {
            "FunctionDef"
        };
        Ok(build_node(
            node_name,
            &[
                value::str_alloc(name),
                arguments,
                value::list_new(body),
                value::list_new(Vec::new()),
                returns.unwrap_or(NONE),
                type_comment,
                value::list_new(Vec::new()),
            ],
            &[],
        ))
    }

    fn parse_parameters(
        &self,
        code: &[char],
        start: usize,
        end: usize,
        line: &LogicalLine,
    ) -> Result<i64, ParseFailure> {
        let params = &code[start..end];
        let mut posonlyargs = Vec::new();
        let mut args = Vec::new();
        let mut vararg = NONE;
        let mut kwonlyargs = Vec::new();
        let mut kw_defaults = Vec::new();
        let mut kwarg = NONE;
        let mut defaults = Vec::new();
        let mut keyword_only = false;
        let mut seen_vararg = false;
        let mut seen_kwarg = false;
        let mut seen_star = false;
        for (range_start, range_end) in split_top_level_ranges(params, ',') {
            let (item_start, item_end) = trim_char_range(params, range_start, range_end);
            if item_start == item_end {
                continue;
            }
            let item: Vec<char> = params[item_start..item_end].to_vec();
            let trimmed = char_slice(&item, 0, item.len());
            if trimmed == "/" {
                if self.version < 8 || seen_star || seen_kwarg {
                    return Err(ParseFailure::Syntax("invalid syntax".to_string()));
                }
                posonlyargs.append(&mut args);
                continue;
            }
            if trimmed == "*" {
                if seen_star || seen_kwarg {
                    return Err(ParseFailure::Syntax("invalid syntax".to_string()));
                }
                keyword_only = true;
                seen_star = true;
                continue;
            }
            let type_comment_offset = start + item_start + (item_end - item_start) - 1;
            let type_comment = self.arg_type_comment(line, type_comment_offset);
            if let Some(rest) = trimmed.strip_prefix("**") {
                if seen_kwarg {
                    return Err(ParseFailure::Syntax("invalid syntax".to_string()));
                }
                let (name, annotation, default) = self.parse_parameter_text(rest)?;
                if annotation != NONE || default != NONE {
                    return Err(ParseFailure::Syntax("invalid syntax".to_string()));
                }
                kwarg = build_node("arg", &[value::str_alloc(name), NONE, type_comment], &[]);
                seen_kwarg = true;
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('*') {
                if seen_vararg || seen_kwarg {
                    return Err(ParseFailure::Syntax("invalid syntax".to_string()));
                }
                let (name, annotation, default) = self.parse_parameter_text(rest)?;
                if default != NONE {
                    return Err(ParseFailure::Syntax("invalid syntax".to_string()));
                }
                vararg = build_node(
                    "arg",
                    &[value::str_alloc(name), annotation, type_comment],
                    &[],
                );
                seen_vararg = true;
                keyword_only = true;
                continue;
            }
            let (name, annotation, default) = self.parse_parameter_text(&trimmed)?;
            let arg = build_node(
                "arg",
                &[value::str_alloc(name), annotation, type_comment],
                &[],
            );
            if keyword_only {
                kwonlyargs.push(arg);
                kw_defaults.push(default);
            } else {
                args.push(arg);
                if default != NONE {
                    defaults.push(default);
                }
            }
        }
        Ok(build_node(
            "arguments",
            &[
                value::list_new(posonlyargs),
                value::list_new(args),
                vararg,
                value::list_new(kwonlyargs),
                value::list_new(kw_defaults),
                kwarg,
                value::list_new(defaults),
            ],
            &[],
        ))
    }

    /// Parses `name[: annotation][= default]` from a parameter.
    fn parse_parameter_text(&self, text: &str) -> Result<(String, i64, i64), ParseFailure> {
        let chars: Vec<char> = text.chars().collect();
        let mut index = skip_char_spaces(&chars, 0);
        let name_start = index;
        while index < chars.len() && is_identifier_char(chars[index]) {
            index += 1;
        }
        if index == name_start {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let name = char_slice(&chars, name_start, index);
        if is_reserved_identifier(&name) {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let mut position = skip_char_spaces(&chars, index);
        let mut annotation = NONE;
        if chars.get(position) == Some(&':') {
            let annotation_start = position + 1;
            let equals = find_assignment_equals(&chars[annotation_start..])
                .first()
                .map(|offset| annotation_start + *offset);
            let annotation_end = equals.unwrap_or(chars.len());
            let annotation_text = char_slice(&chars, annotation_start, annotation_end);
            annotation = self.parse_expression(annotation_text.trim())?;
            position = annotation_end;
        }
        let mut default = NONE;
        let equals = find_assignment_equals(&chars[position..])
            .first()
            .map(|offset| position + *offset);
        if let Some(equals_position) = equals {
            let default_text = char_slice(&chars, equals_position + 1, chars.len());
            default = self.parse_expression(default_text.trim())?;
        } else {
            let rest = char_slice(&chars, position, chars.len());
            if !rest.trim().is_empty() {
                return Err(ParseFailure::Syntax("invalid syntax".to_string()));
            }
        }
        Ok((name, annotation, default))
    }

    fn arg_type_comment(&self, line: &LogicalLine, offset: usize) -> i64 {
        if !self.type_comments {
            return NONE;
        }
        let Some(index) = line.part_index_for_offset(offset) else {
            return NONE;
        };
        // The closing `):` part carries the function's own type comment.
        if index + 1 >= line.parts.len() {
            return NONE;
        }
        let Some(comment) = &line.parts[index].comment else {
            return NONE;
        };
        match split_type_comment(&comment.text) {
            Some((false, text)) => value::str_alloc(text.to_string()),
            _ => NONE,
        }
    }

    fn parse_for(&mut self, indent: usize, is_async: bool) -> Result<i64, ParseFailure> {
        if is_async && self.version < 5 {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let line = &self.lines[self.index];
        let header = header_without_colon(line)?;
        let keyword = if is_async { "async for" } else { "for" };
        let rest = strip_keyword_prefix(&header, keyword);
        let Some(in_position) = find_top_level_chars(&rest, &['i', 'n']) else {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        };
        let target_text = char_slice(&rest, 0, in_position);
        let iter_text = char_slice(&rest, in_position + 2, rest.len());
        let target = self.parse_expression(target_text.trim())?;
        let iter = self.parse_expression(iter_text.trim())?;
        let type_comment = self.take_type_comment(line.last_comment());
        self.index += 1;
        let body = self.parse_suite(indent)?;
        let node_name = if is_async { "AsyncFor" } else { "For" };
        Ok(build_node(
            node_name,
            &[
                target,
                iter,
                value::list_new(body),
                value::list_new(Vec::new()),
                type_comment,
            ],
            &[],
        ))
    }

    fn parse_with(&mut self, indent: usize, is_async: bool) -> Result<i64, ParseFailure> {
        if is_async && self.version < 5 {
            return Err(ParseFailure::Syntax("invalid syntax".to_string()));
        }
        let line = &self.lines[self.index];
        let header = header_without_colon(line)?;
        let keyword = if is_async { "async with" } else { "with" };
        let mut rest = strip_keyword_prefix(&header, keyword);
        if rest.first() == Some(&'(') {
            if let Some(close) = matching_close(&rest, 0) {
                if close + 1 == rest.len() {
                    rest = rest[1..close].to_vec();
                }
            }
        }
        let mut items = Vec::new();
        for (range_start, range_end) in split_top_level_ranges(&rest, ',') {
            let (item_start, item_end) = trim_char_range(&rest, range_start, range_end);
            if item_start == item_end {
                continue;
            }
            let item: Vec<char> = rest[item_start..item_end].to_vec();
            let (context_text, optional_text) =
                match find_top_level_chars(&item, &['a', 's']) {
                    Some(position) => (
                        char_slice(&item, 0, position),
                        Some(char_slice(&item, position + 2, item.len())),
                    ),
                    None => (char_slice(&item, 0, item.len()), None),
                };
            let context = self.parse_expression(context_text.trim())?;
            let optional = match optional_text {
                Some(text) if !text.trim().is_empty() => Some(self.parse_expression(text.trim())?),
                _ => None,
            };
            items.push(build_node(
                "withitem",
                &[context, optional.unwrap_or(NONE)],
                &[],
            ));
        }
        let type_comment = self.take_type_comment(line.last_comment());
        self.index += 1;
        let body = self.parse_suite(indent)?;
        let node_name = if is_async { "AsyncWith" } else { "With" };
        Ok(build_node(
            node_name,
            &[value::list_new(items), value::list_new(body), type_comment],
            &[],
        ))
    }

    fn parse_while(&mut self, indent: usize) -> Result<i64, ParseFailure> {
        let line = &self.lines[self.index];
        let header = header_without_colon(line)?;
        let rest = strip_keyword_prefix(&header, "while");
        self.reject_type_comment(line.last_comment())?;
        let test = self.parse_expression(char_slice(&rest, 0, rest.len()).trim())?;
        self.index += 1;
        let body = self.parse_suite(indent)?;
        Ok(build_node(
            "While",
            &[test, value::list_new(body), value::list_new(Vec::new())],
            &[],
        ))
    }

    fn parse_try(&mut self, indent: usize) -> Result<i64, ParseFailure> {
        {
            let line = &self.lines[self.index];
            self.reject_type_comment(line.last_comment())?;
        }
        self.index += 1;
        let body = self.parse_suite(indent)?;
        let mut handlers = Vec::new();
        let mut orelse = Vec::new();
        let mut finalbody = Vec::new();
        loop {
            while self.index < self.lines.len() && self.lines[self.index].trimmed().is_empty() {
                self.index += 1;
            }
            let Some(line) = self.lines.get(self.index) else {
                break;
            };
            if line.indent != indent {
                break;
            }
            let word = first_word(line.trimmed()).to_string();
            let comment = line.last_comment().map(str::to_string);
            match word.as_str() {
                "except" => {
                    self.reject_type_comment(comment.as_deref())?;
                    let header = header_without_colon(&self.lines[self.index])?;
                    let rest = strip_keyword_prefix(&header, "except");
                    let (handler_type, handler_name) = if rest.is_empty() {
                        (NONE, NONE)
                    } else {
                        match find_top_level_chars(&rest, &['a', 's']) {
                            Some(position) => {
                                let ty = char_slice(&rest, 0, position);
                                let name = char_slice(&rest, position + 2, rest.len());
                                (
                                    self.parse_expression(ty.trim())?,
                                    value::str_alloc(name.trim().to_string()),
                                )
                            }
                            None => (
                                self.parse_expression(char_slice(&rest, 0, rest.len()).trim())?,
                                NONE,
                            ),
                        }
                    };
                    self.index += 1;
                    let handler_body = self.parse_suite(indent)?;
                    handlers.push(build_node(
                        "ExceptHandler",
                        &[handler_type, handler_name, value::list_new(handler_body)],
                        &[],
                    ));
                }
                "else" => {
                    self.reject_type_comment(comment.as_deref())?;
                    self.index += 1;
                    orelse = self.parse_suite(indent)?;
                }
                "finally" => {
                    self.reject_type_comment(comment.as_deref())?;
                    self.index += 1;
                    finalbody = self.parse_suite(indent)?;
                    break;
                }
                _ => break,
            }
        }
        Ok(build_node(
            "Try",
            &[
                value::list_new(body),
                value::list_new(handlers),
                value::list_new(orelse),
                value::list_new(finalbody),
            ],
            &[],
        ))
    }
}

// ---------------------------------------------------------------------------
// Expression parser
// ---------------------------------------------------------------------------

/// Bounds recursive descent so malformed input cannot exhaust the stack.
const MAX_EXPR_DEPTH: usize = 256;

struct ExprParser {
    chars: Vec<char>,
    position: usize,
    depth: usize,
<<<<<<< HEAD
    /// Source position of every character index (plus the end sentinel).
    positions: Vec<(usize, usize)>,
=======
    version: u16,
>>>>>>> main
}

impl ExprParser {
    fn new_with_version(source: &str, version: u16) -> ExprParser {
        ExprParser {
            chars: source.chars().collect(),
            position: 0,
            depth: 0,
<<<<<<< HEAD
            positions: text_positions(source, 1, 0),
=======
            version,
>>>>>>> main
        }
    }

    fn with_positions(source: &str, positions: Vec<(usize, usize)>) -> ExprParser {
        let chars: Vec<char> = source.chars().collect();
        let positions = if positions.len() == chars.len() + 1 {
            positions
        } else {
            text_positions(source, 1, 0)
        };
        ExprParser {
            chars,
            position: 0,
            depth: 0,
            positions,
        }
    }

    fn pos(&self, index: usize) -> (usize, usize) {
        self.positions
            .get(index)
            .copied()
            .or_else(|| self.positions.last().copied())
            .unwrap_or((1, 0))
    }

    /// Start index of the next expression, with leading whitespace skipped.
    fn span_start(&mut self) -> usize {
        self.skip_ws();
        self.position
    }

    /// Sets the span of `node` from `start` to the parser's current position
    /// unless the node already carries a (more precise) position.
    fn apply_span(&self, node: i64, start: usize, end: usize) {
        if node == NONE || !is_ast_instance(node) || field(node, "lineno") != NONE {
            return;
        }
        let (start_line, start_col) = self.pos(start.min(end));
        let (end_line, end_col) = self.pos(end.max(start));
        set_node_position(node, start_line, start_col, end_line, end_col);
    }

    fn apply_span_here(&self, node: i64, start: usize) {
        self.apply_span(node, start, self.position);
    }

    /// Source start `(lineno, col_offset)` of an already-positioned node.
    fn node_start(&self, node: i64) -> Option<(usize, usize)> {
        let line = position_value(node, "lineno")?;
        let col = position_value(node, "col_offset")?;
        Some((line, col))
    }

    fn apply_span_from_start(&self, node: i64, start: (usize, usize)) {
        if node == NONE || !is_ast_instance(node) || field(node, "lineno") != NONE {
            return;
        }
        let (end_line, end_col) = self.pos(self.position);
        set_node_position(node, start.0, start.1, end_line, end_col);
    }

    fn parse_eval(&mut self) -> Result<i64, String> {
        self.skip_ws();
        let value = self.parse_test()?;
        self.skip_ws();
        if self.position != self.chars.len() {
            return Err(self.unexpected("trailing characters"));
        }
        Ok(value)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.position + offset).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.position += 1;
        Some(ch)
    }

    fn skip_ws(&mut self) {
        loop {
            match self.peek() {
                Some(ch) if ch.is_whitespace() => self.position += 1,
                Some('#') => {
                    while let Some(ch) = self.peek() {
                        self.position += 1;
                        if ch == '\n' {
                            break;
                        }
                    }
                }
                Some('\\') if self.peek_at(1) == Some('\n') => self.position += 2,
                _ => break,
            }
        }
    }

    fn unexpected(&self, detail: &str) -> String {
        match self.peek() {
            Some(ch) => format!("unexpected character {ch:?} ({detail})"),
            None => format!("unexpected end of input ({detail})"),
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        self.skip_ws();
        if self.advance() == Some(expected) {
            Ok(())
        } else {
            Err(self.unexpected(&format!("expected '{expected}'")))
        }
    }

    fn eat(&mut self, expected: char) -> bool {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_EXPR_DEPTH {
            return Err("expression is nested too deeply".to_string());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_test(&mut self) -> Result<i64, String> {
        self.enter()?;
        let start = self.span_start();
        let result = self.parse_test_inner();
        self.leave();
        if let Ok(node) = &result {
            self.apply_span_here(*node, start);
        }
        result
    }

    /// Parses a conditional expression or a lambda, the two forms that sit
    /// below `or` in CPython's expression grammar.
    fn parse_test_inner(&mut self) -> Result<i64, String> {
        if self.eat_word("yield") {
            if self.eat_word("from") {
                let value = self.parse_test()?;
                return Ok(build_node("YieldFrom", &[value], &[]));
            }
            let value = if self.expression_follows() {
                let first = self.parse_test()?;
                if self.peek_after_ws() == Some(',') {
                    let mut items = vec![first];
                    loop {
                        if !self.eat(',') {
                            break;
                        }
                        self.skip_ws();
                        match self.peek() {
                            None => break,
                            Some(')' | ']' | '}' | ';' | ':') => break,
                            _ => {}
                        }
                        items.push(self.parse_test()?);
                    }
                    let context = self.load_context()?;
                    build_node("Tuple", &[value::list_new(items), context], &[])
                } else {
                    first
                }
            } else {
                NONE
            };
            return Ok(build_node("Yield", &[value], &[]));
        }
        if self.eat_word("lambda") {
            return self.parse_lambda();
        }
        let body = self.parse_or()?;
        if self.eat_word("if") {
            let test = self.parse_or()?;
            if !self.eat_word("else") {
                return Err("expected 'else' in conditional expression".to_string());
            }
            let orelse = self.parse_test()?;
            return Ok(build_node("IfExp", &[test, body, orelse], &[]));
        }
        Ok(body)
    }

    /// Whether the next token can start an expression (used for bare `yield`).
    fn expression_follows(&mut self) -> bool {
        match self.peek_after_ws() {
            None => false,
            Some(ch) => !matches!(ch, ')' | ']' | '}' | ',' | ';' | ':'),
        }
    }

    fn peek_after_ws(&mut self) -> Option<char> {
        self.skip_ws();
        self.peek()
    }

    /// Parses a lambda's parameter list up to its `:` and then the body.
    fn parse_lambda(&mut self) -> Result<i64, String> {
        let chars = &self.chars;
        let mut index = self.position;
        let mut depth = 0i32;
        let mut colon = None;
        while index < chars.len() {
            let ch = chars[index];
            match ch {
                '\'' | '"' => {
                    let quote = ch;
                    let triple = chars.get(index + 1).copied() == Some(quote)
                        && chars.get(index + 2).copied() == Some(quote);
                    index += if triple { 3 } else { 1 };
                    while index < chars.len() {
                        let inner = chars[index];
                        index += 1;
                        if inner == '\\' {
                            index += 1;
                            continue;
                        }
                        if inner == quote {
                            if !triple {
                                break;
                            }
                            if chars.get(index).copied() == Some(quote)
                                && chars.get(index + 1).copied() == Some(quote)
                            {
                                index += 2;
                                break;
                            }
                        }
                    }
                }
                '(' | '[' | '{' => {
                    depth += 1;
                    index += 1;
                }
                ')' | ']' | '}' => {
                    depth -= 1;
                    index += 1;
                }
                ':' if depth == 0 => {
                    colon = Some(index);
                    break;
                }
                _ => index += 1,
            }
        }
        let Some(colon) = colon else {
            return Err("expected ':' in lambda".to_string());
        };
        let params: String = self.chars[self.position..colon].iter().collect();
        self.position = colon + 1;
        let arguments = match parse_arguments(&params) {
            Ok(arguments) => arguments,
            Err(StatementError::Syntax(message)) => return Err(message),
            Err(StatementError::Unsupported(keyword)) => {
                return Err(format!("unexpected keyword {keyword:?} in lambda"))
            }
        };
        let body = self.parse_test()?;
        Ok(build_node("Lambda", &[arguments, body], &[]))
    }

    fn parse_or(&mut self) -> Result<i64, String> {
        let start = self.span_start();
        let first = self.parse_and()?;
        let mut values = vec![first];
        while self.eat_word("or") {
            values.push(self.parse_and()?);
        }
        if values.len() == 1 {
            return Ok(first);
        }
        let op = operator_instance("Or").ok_or_else(|| "missing ast.Or class".to_string())?;
        let values = value::list_new(values);
        let node = build_node("BoolOp", &[op, values], &[]);
        self.apply_span_here(node, start);
        Ok(node)
    }

    fn parse_and(&mut self) -> Result<i64, String> {
        let start = self.span_start();
        let first = self.parse_not()?;
        let mut values = vec![first];
        while self.eat_word("and") {
            values.push(self.parse_not()?);
        }
        if values.len() == 1 {
            return Ok(first);
        }
        let op = operator_instance("And").ok_or_else(|| "missing ast.And class".to_string())?;
        let values = value::list_new(values);
        let node = build_node("BoolOp", &[op, values], &[]);
        self.apply_span_here(node, start);
        Ok(node)
    }

    fn parse_not(&mut self) -> Result<i64, String> {
        let start = self.span_start();
        if self.eat_word("not") {
            let operand = self.parse_not()?;
            let op = operator_instance("Not").ok_or_else(|| "missing ast.Not class".to_string())?;
            let node = build_node("UnaryOp", &[op, operand], &[]);
            self.apply_span_here(node, start);
            return Ok(node);
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<i64, String> {
        let start = self.span_start();
        let left = self.parse_bit_or()?;
        let mut ops = Vec::new();
        let mut comparators = Vec::new();
        loop {
            let Some(op) = self.comparison_operator() else {
                break;
            };
            ops.push(operator_instance(op).ok_or_else(|| format!("missing ast.{op} class"))?);
            comparators.push(self.parse_bit_or()?);
        }
        if ops.is_empty() {
            return Ok(left);
        }
        let ops = value::list_new(ops);
        let comparators = value::list_new(comparators);
        let node = build_node("Compare", &[left, ops, comparators], &[]);
        self.apply_span_here(node, start);
        Ok(node)
    }

    fn comparison_operator(&mut self) -> Option<&'static str> {
        self.skip_ws();
        if self.eat_str("<=") {
            return Some("LtE");
        }
        if self.eat_str(">=") {
            return Some("GtE");
        }
        if self.eat_str("==") {
            return Some("Eq");
        }
        if self.eat_str("!=") {
            return Some("NotEq");
        }
        if self.eat_str("<") {
            return Some("Lt");
        }
        if self.eat_str(">") {
            return Some("Gt");
        }
        if self.eat_word("is") {
            if self.eat_word("not") {
                return Some("IsNot");
            }
            return Some("Is");
        }
        if self.eat_word("not") {
            if self.eat_word("in") {
                return Some("NotIn");
            }
            // Not a comparison; the `not` belongs to the next expression.
            return None;
        }
        if self.eat_word("in") {
            return Some("In");
        }
        None
    }

    fn parse_bit_or(&mut self) -> Result<i64, String> {
        self.parse_binary(|parser| parser.parse_bit_xor(), "|", "BitOr")
    }

    fn parse_bit_xor(&mut self) -> Result<i64, String> {
        self.parse_binary(|parser| parser.parse_bit_and(), "^", "BitXor")
    }

    fn parse_bit_and(&mut self) -> Result<i64, String> {
        self.parse_binary(|parser| parser.parse_shift(), "&", "BitAnd")
    }

    fn parse_shift(&mut self) -> Result<i64, String> {
        let mut left = self.parse_arith()?;
        loop {
            let op = if self.eat_str("<<") {
                "LShift"
            } else if self.eat_str(">>") {
                "RShift"
            } else {
                break;
            };
            let right = self.parse_arith()?;
            left = self.binary_node(left, op, right)?;
        }
        Ok(left)
    }

    fn parse_arith(&mut self) -> Result<i64, String> {
        let mut left = self.parse_term()?;
        loop {
            let op = if self.eat_str("+") {
                "Add"
            } else if self.eat_str("-") {
                "Sub"
            } else {
                break;
            };
            let right = self.parse_term()?;
            left = self.binary_node(left, op, right)?;
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<i64, String> {
        let mut left = self.parse_factor()?;
        loop {
            let op = if self.eat_str("//") {
                "FloorDiv"
            } else if self.eat_str("**") {
                // `**` binds tighter than the multiplicative operators; parse
                // it here only after `parse_factor` already handled it, so a
                // stray occurrence is a syntax error.
                return Err("unexpected '**'".to_string());
            } else if self.eat_str("*") {
                "Mult"
            } else if self.eat_str("@") {
                if self.version < 5 {
                    return Err("invalid syntax".to_string());
                }
                "MatMult"
            } else if self.eat_str("/") {
                "Div"
            } else if self.eat_str("%") {
                "Mod"
            } else {
                break;
            };
            let right = self.parse_factor()?;
            left = self.binary_node(left, op, right)?;
        }
        Ok(left)
    }

    fn parse_factor(&mut self) -> Result<i64, String> {
        let start = self.span_start();
        let op = match self.peek() {
            Some('+') => Some("UAdd"),
            Some('-') => Some("USub"),
            Some('~') => Some("Invert"),
            _ => None,
        };
        if let Some(op) = op {
            self.position += 1;
            let operand = self.parse_factor()?;
            let op = operator_instance(op).ok_or_else(|| format!("missing ast.{op} class"))?;
            let node = build_node("UnaryOp", &[op, operand], &[]);
            self.apply_span_here(node, start);
            return Ok(node);
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Result<i64, String> {
        let start = self.span_start();
        let base = if self.eat_word("await") {
            let value = self.parse_primary()?;
            let node = build_node("Await", &[value], &[]);
            self.apply_span_here(node, start);
            node
        } else {
            self.parse_primary()?
        };
        if self.eat_str("**") {
            let exponent = self.parse_factor()?;
            return self.binary_node(base, "Pow", exponent);
        }
        Ok(base)
    }

    fn parse_binary<F>(
        &mut self,
        mut next: F,
        operator: &str,
        name: &'static str,
    ) -> Result<i64, String>
    where
        F: FnMut(&mut ExprParser) -> Result<i64, String>,
    {
        let mut left = next(self)?;
        while self.eat_str(operator) {
            let right = next(self)?;
            left = self.binary_node(left, name, right)?;
        }
        Ok(left)
    }

    fn binary_node(&mut self, left: i64, op: &str, right: i64) -> Result<i64, String> {
        let op = operator_instance(op).ok_or_else(|| format!("missing ast.{op} class"))?;
        let node = build_node("BinOp", &[left, op, right], &[]);
        if let Some(start) = self.node_start(left) {
            self.apply_span_from_start(node, start);
        }
        Ok(node)
    }

    fn parse_primary(&mut self) -> Result<i64, String> {
<<<<<<< HEAD
        let start = self.span_start();
=======
        self.skip_ws();
        if self.eat_word("await") {
            if self.version < 5 {
                return Err("invalid syntax".to_string());
            }
            let value = self.parse_primary()?;
            return Ok(build_node("Await", &[value], &[]));
        }
>>>>>>> main
        let mut value = self.parse_atom()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('(') => {
                    self.position += 1;
                    value = self.parse_call(value)?;
                    self.apply_span_here(value, start);
                }
                Some('[') => {
                    self.position += 1;
                    let slice = self.parse_subscript()?;
                    let context = self.load_context()?;
                    value = build_node("Subscript", &[value, slice, context], &[]);
                    self.apply_span_here(value, start);
                }
                Some('.') => {
                    self.position += 1;
                    self.skip_ws();
                    let Some(name) = self.parse_identifier() else {
                        return Err("expected an attribute name after '.'".to_string());
                    };
                    let attr = value::str_alloc(name);
                    let context = self.load_context()?;
                    value = build_node("Attribute", &[value, attr, context], &[]);
                    self.apply_span_here(value, start);
                }
                _ => break,
            }
        }
        self.apply_span_here(value, start);
        Ok(value)
    }

    fn parse_atom(&mut self) -> Result<i64, String> {
        self.skip_ws();
        match self.peek() {
            None => Err("unexpected end of input".to_string()),
            Some('(') => {
                self.position += 1;
                self.skip_ws();
                if self.eat(')') {
                    let context = self.load_context()?;
                    return Ok(build_node(
                        "Tuple",
                        &[value::list_new(Vec::new()), context],
                        &[],
                    ));
                }
                let mut first = self.parse_test()?;
                self.skip_ws();
                if self.eat_str(":=") {
                    let value = self.parse_test()?;
                    let target = first;
                    first = build_node("NamedExpr", &[target, value], &[]);
                    if let Some(start) = self.node_start(target) {
                        self.apply_span_from_start(first, start);
                    }
                }
                self.skip_ws();
                if self.comprehension_follows() {
                    let generators = self.parse_comprehensions()?;
                    self.expect(')')?;
                    return Ok(build_node(
                        "GeneratorExp",
                        &[first, value::list_new(generators)],
                        &[],
                    ));
                }
                if self.eat(',') {
                    let mut items = vec![first];
                    loop {
                        self.skip_ws();
                        if self.eat(')') {
                            break;
                        }
                        items.push(self.parse_test()?);
                        self.skip_ws();
                        if !self.eat(',') {
                            self.expect(')')?;
                            break;
                        }
                    }
                    let context = self.load_context()?;
                    Ok(build_node(
                        "Tuple",
                        &[value::list_new(items), context],
                        &[],
                    ))
                } else {
                    self.expect(')')?;
                    Ok(first)
                }
            }
            Some('[') => {
                self.position += 1;
                self.skip_ws();
                if self.eat(']') {
<<<<<<< HEAD
                    let context = self.load_context()?;
                    return Ok(build_node(
                        "List",
                        &[value::list_new(Vec::new()), context],
                        &[],
                    ));
                }
                let first = self.parse_test()?;
                self.skip_ws();
                if self.comprehension_follows() {
                    let generators = self.parse_comprehensions()?;
                    self.expect(']')?;
                    return Ok(build_node(
                        "ListComp",
                        &[first, value::list_new(generators)],
                        &[],
                    ));
                }
                let mut items = vec![first];
                loop {
                    if self.eat(']') {
                        break;
                    }
                    self.expect(',')?;
                    self.skip_ws();
                    if self.eat(']') {
                        break;
                    }
                    items.push(self.parse_test()?);
                    self.skip_ws();
                }
                let context = self.load_context()?;
                Ok(build_node(
                    "List",
                    &[value::list_new(items), context],
=======
                    return Ok(build_node("List", &[value::list_new(Vec::new())], &[]));
                }
                let first = self.parse_test()?;
                self.skip_ws();
                let mut generators = Vec::new();
                loop {
                    let is_async = if self.eat_word("for") {
                        false
                    } else if self.eat_word("async") {
                        if !self.eat_word("for") {
                            return Err("expected 'for' after 'async'".to_string());
                        }
                        if self.version < 6 {
                            return Err("invalid syntax".to_string());
                        }
                        true
                    } else {
                        break;
                    };
                    let target = self.parse_bit_or()?;
                    if !self.eat_word("in") {
                        return Err("expected 'in' in comprehension".to_string());
                    }
                    let iter = self.parse_bit_or()?;
                    let mut ifs = Vec::new();
                    loop {
                        self.skip_ws();
                        if self.eat_word("if") {
                            ifs.push(self.parse_bit_or()?);
                        } else {
                            break;
                        }
                    }
                    let is_async_value = ops::int_result(if is_async { 1 } else { 0 });
                    generators.push(build_node(
                        "comprehension",
                        &[target, iter, value::list_new(ifs), is_async_value],
                        &[],
                    ));
                }
                if generators.is_empty() {
                    let mut items = vec![first];
                    loop {
                        self.skip_ws();
                        if self.eat(']') {
                            break;
                        }
                        self.expect(',')?;
                        self.skip_ws();
                        if self.eat(']') {
                            break;
                        }
                        items.push(self.parse_test()?);
                    }
                    return Ok(build_node("List", &[value::list_new(items)], &[]));
                }
                self.skip_ws();
                self.expect(']')?;
                Ok(build_node(
                    "ListComp",
                    &[first, value::list_new(generators)],
>>>>>>> main
                    &[],
                ))
            }
            Some('{') => {
                self.position += 1;
                self.skip_ws();
                if self.eat('}') {
                    return Ok(build_node(
                        "Dict",
                        &[value::list_new(Vec::new()), value::list_new(Vec::new())],
                        &[],
                    ));
                }
                let mut keys = Vec::new();
                let mut values = Vec::new();
                let mut is_dict = false;
                loop {
                    self.skip_ws();
                    if self.eat_str("**") {
                        keys.push(NONE);
                        values.push(self.parse_test()?);
                        is_dict = true;
                    } else {
                        let first = self.parse_test()?;
                        self.skip_ws();
                        if self.eat(':') {
                            is_dict = true;
                            keys.push(first);
                            values.push(self.parse_test()?);
                        } else {
                            keys.push(first);
                        }
                    }
                    self.skip_ws();
                    if self.comprehension_follows() {
                        let generators = self.parse_comprehensions()?;
                        self.expect('}')?;
                        if is_dict {
                            if keys.len() != 1 || values.len() != 1 {
                                return Err(
                                    "dict comprehension needs a single key/value pair".to_string()
                                );
                            }
                            return Ok(build_node(
                                "DictComp",
                                &[keys[0], values[0], value::list_new(generators)],
                                &[],
                            ));
                        }
                        return Ok(build_node(
                            "SetComp",
                            &[keys[0], value::list_new(generators)],
                            &[],
                        ));
                    }
                    if self.eat('}') {
                        break;
                    }
                    self.expect(',')?;
                    self.skip_ws();
                    if self.eat('}') {
                        break;
                    }
                }
                if is_dict {
                    Ok(build_node(
                        "Dict",
                        &[value::list_new(keys), value::list_new(values)],
                        &[],
                    ))
                } else {
                    Ok(build_node("Set", &[value::list_new(keys)], &[]))
                }
            }
            Some('*') => {
                self.position += 1;
                let value = self.parse_test()?;
                let context = self.load_context()?;
                Ok(build_node("Starred", &[value, context], &[]))
            }
            Some(_) if self.format_string_prefix().is_some() => self.parse_format_string(),
            Some(_) if self.string_prefix().is_some() => {
                let constant = self.parse_string_constant()?;
                Ok(build_node("Constant", &[constant], &[]))
            }
            Some('.')
                if self.peek_at(1) == Some('.') && self.peek_at(2) == Some('.') =>
            {
                self.position += 3;
                let ellipsis = crate::modules::module_get_by_name("builtins", "Ellipsis");
                Ok(build_node("Constant", &[ellipsis], &[]))
            }
            Some(ch) if ch.is_ascii_digit() || ch == '.' => {
                let number = self.parse_number()?;
                Ok(build_node("Constant", &[number], &[]))
            }
            Some(ch) if ch == '_' || ch.is_alphanumeric() => {
                let Some(name) = self.parse_identifier() else {
                    return Err("invalid identifier".to_string());
                };
                if let Some(quote) = self.peek() {
                    if (quote == '\'' || quote == '"') && is_fstring_prefix(&name) {
                        return self.parse_fstring(quote);
                    }
                }
                match name.as_str() {
                    "True" => Ok(build_node("Constant", &[value::TRUE], &[])),
                    "False" => Ok(build_node("Constant", &[value::FALSE], &[])),
                    "None" => Ok(build_node("Constant", &[NONE], &[])),
<<<<<<< HEAD
                    "and" | "or" | "not" | "in" | "is" | "if" | "else" | "for" | "lambda" => {
                        Err(format!("unexpected keyword {name:?}"))
                    }
                    _ => {
                        let context = self.load_context()?;
                        Ok(build_node(
                            "Name",
                            &[value::str_alloc(name), context],
                            &[],
                        ))
                    }
=======
                    "and" | "or" | "not" | "in" | "is" | "if" | "else" | "for" | "lambda"
                    | "async" | "await" => Err(format!("unexpected keyword {name:?}")),
                    _ => Ok(build_node("Name", &[value::str_alloc(name)], &[])),
>>>>>>> main
                }
            }
            Some(other) => Err(format!("unexpected character {other:?}")),
        }
    }

<<<<<<< HEAD
    /// Whether the cursor is followed by a comprehension clause (`for` or
    /// `async for`), leaving the position untouched.
    fn comprehension_follows(&mut self) -> bool {
        let saved = self.position;
        let is_async = self.eat_word("async") && self.eat_word("for");
        self.position = saved;
        if is_async {
            return true;
        }
        let plain = self.eat_word("for");
        self.position = saved;
        plain
    }

    /// Parses the `for`/`if` clauses of a comprehension.
    fn parse_comprehensions(&mut self) -> Result<Vec<i64>, String> {
        let mut generators = Vec::new();
        loop {
            let start = self.span_start();
            let saved = self.position;
            let is_async = self.eat_word("async");
            if !self.eat_word("for") {
                self.position = saved;
                break;
            }
            let target = self.parse_comprehension_target()?;
            if !self.eat_word("in") {
                return Err("expected 'in' in a comprehension".to_string());
            }
            let iter = self.parse_or()?;
            let mut ifs = Vec::new();
            while self.eat_word("if") {
                ifs.push(self.parse_or()?);
            }
            let async_flag = if is_async { TRUE } else { FALSE };
            let node = build_node(
                "comprehension",
                &[
                    target,
                    iter,
                    value::list_new(ifs),
                    async_flag,
                ],
                &[],
            );
            self.apply_span_here(node, start);
            generators.push(node);
        }
        if generators.is_empty() {
            return Err("expected a comprehension clause".to_string());
        }
        Ok(generators)
    }

    /// A comprehension target, including a bare tuple target (`for a, b in`).
    ///
    /// Targets use the `star_targets` grammar, not a full expression: `for i
    /// in x` must stop at `in` instead of parsing `i in x` as a comparison.
    fn parse_comprehension_target(&mut self) -> Result<i64, String> {
        let first = self.parse_primary()?;
        self.skip_ws();
        if self.peek() != Some(',') {
            self.set_target_context(first);
            return Ok(first);
        }
        let mut items = vec![first];
        loop {
            if !self.eat(',') {
                break;
            }
            self.skip_ws();
            if self.check_word("in") {
                break;
            }
            items.push(self.parse_primary()?);
            self.skip_ws();
            if self.peek() != Some(',') {
                break;
            }
        }
        let context = self.load_context()?;
        let tuple = build_node(
            "Tuple",
            &[value::list_new(items), context],
            &[],
        );
        self.set_target_context(tuple);
        Ok(tuple)
    }

    fn set_target_context(&self, target: i64) {
        if let Some(context) = operator_instance("Store") {
            set_context(target, context);
        }
    }

    /// Non-consuming `NAME` check.
    fn check_word(&mut self, word: &str) -> bool {
        let saved = self.position;
        let found = self.eat_word(word);
        self.position = saved;
        found
    }

=======
>>>>>>> main
    fn parse_call(&mut self, function: i64) -> Result<i64, String> {
        let mut args = Vec::new();
        let mut keywords = Vec::new();
        loop {
            self.skip_ws();
            if self.eat(')') {
                break;
            }
            if self.eat_str("**") {
                let start = self.position.saturating_sub(2);
                let value = self.parse_test()?;
                let keyword = build_node("keyword", &[NONE, value], &[]);
                self.apply_span_here(keyword, start);
                keywords.push(keyword);
            } else if self.eat_str("*") {
                let start = self.position.saturating_sub(1);
                let value = self.parse_test()?;
                let context = self.load_context()?;
                let starred = build_node("Starred", &[value, context], &[]);
                self.apply_span_here(starred, start);
                args.push(starred);
            } else if let Some(name) = self.peek_keyword_argument() {
                let start = self.span_start();
                let _ = self.parse_identifier();
                self.skip_ws();
                self.expect('=')?;
                let value = self.parse_test()?;
                let name_value = value::str_alloc(name);
                let keyword = build_node("keyword", &[name_value, value], &[]);
                self.apply_span_here(keyword, start);
                keywords.push(keyword);
            } else {
                let argument = self.parse_test()?;
                if args.is_empty() && keywords.is_empty() && self.comprehension_follows() {
                    let generators = self.parse_comprehensions()?;
                    self.expect(')')?;
                    let generator = build_node(
                        "GeneratorExp",
                        &[argument, value::list_new(generators)],
                        &[],
                    );
                    return Ok(build_node(
                        "Call",
                        &[
                            function,
                            value::list_new(vec![generator]),
                            value::list_new(Vec::new()),
                        ],
                        &[],
                    ));
                }
                args.push(argument);
            }
            self.skip_ws();
            if self.eat(')') {
                break;
            }
            self.expect(',')?;
            self.skip_ws();
            if self.eat(')') {
                break;
            }
        }
        Ok(build_node(
            "Call",
            &[function, value::list_new(args), value::list_new(keywords)],
            &[],
        ))
    }

    /// Returns the keyword name when the next tokens are `NAME =` (and not
    /// `NAME ==`), leaving the position untouched.
    fn peek_keyword_argument(&mut self) -> Option<String> {
        let saved = self.position;
        self.skip_ws();
        let name = self.parse_identifier();
        let result = if name.is_some() {
            self.skip_ws();
            if self.peek() == Some('=') && self.peek_at(1) != Some('=') {
                name
            } else {
                None
            }
        } else {
            None
        };
        self.position = saved;
        result
    }

    fn parse_subscript(&mut self) -> Result<i64, String> {
        let mut items = Vec::new();
        let mut saw_comma = false;
        loop {
            self.skip_ws();
            let item = self.parse_subscript_item()?;
            items.push(item);
            self.skip_ws();
            if self.eat(']') {
                break;
            }
            self.expect(',')?;
            saw_comma = true;
            self.skip_ws();
            if self.eat(']') {
                break;
            }
        }
        if items.len() == 1 && !saw_comma {
            Ok(items[0])
        } else {
            let context = self.load_context()?;
            Ok(build_node(
                "Tuple",
                &[value::list_new(items), context],
                &[],
            ))
        }
    }

    fn parse_subscript_item(&mut self) -> Result<i64, String> {
        self.skip_ws();
        let lower = if self.eat(':') {
            NONE
        } else {
            let lower = self.parse_test()?;
            self.skip_ws();
            if self.peek() != Some(':') {
                return Ok(lower);
            }
            self.position += 1;
            lower
        };
        // A slice. `lower` is NONE when the text started with ':'.
        self.skip_ws();
        let upper =
            if self.peek() == Some(':') || self.peek() == Some(',') || self.peek() == Some(']') {
                NONE
            } else {
                self.parse_test()?
            };
        self.skip_ws();
        let step = if self.eat(':') {
            self.skip_ws();
            if self.peek() == Some(',') || self.peek() == Some(']') {
                NONE
            } else {
                self.parse_test()?
            }
        } else {
            NONE
        };
        Ok(build_node("Slice", &[lower, upper, step], &[]))
    }

    fn parse_identifier(&mut self) -> Option<String> {
        let start = self.position;
        while let Some(ch) = self.peek() {
            if ch == '_' || ch.is_alphanumeric() {
                self.position += 1;
            } else {
                break;
            }
        }
        if self.position == start {
            return None;
        }
        Some(self.chars[start..self.position].iter().collect())
    }

    /// The `ast.Load` context instance for a parsed expression node.
    fn load_context(&self) -> Result<i64, String> {
        operator_instance("Load").ok_or_else(|| "missing ast.Load class".to_string())
    }

    fn eat_word(&mut self, word: &str) -> bool {
        self.skip_ws();
        let start = self.position;
        let mut index = start;
        while let Some(ch) = self.chars.get(index) {
            if ch.is_ascii_alphanumeric() || *ch == '_' {
                index += 1;
            } else {
                break;
            }
        }
        if self.chars[start..index].iter().copied().eq(word.chars()) {
            self.position = index;
            true
        } else {
            false
        }
    }

    fn eat_str(&mut self, text: &str) -> bool {
        self.skip_ws();
        let mut index = self.position;
        for expected in text.chars() {
            if self.chars.get(index).copied() != Some(expected) {
                return false;
            }
            index += 1;
        }
        self.position = index;
        true
    }

    fn parse_number(&mut self) -> Result<i64, String> {
        let start = self.position;
        let mut seen_dot = false;
        let mut seen_exponent = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() || ch == '_' {
                self.position += 1;
            } else if ch == '.' && !seen_dot && !seen_exponent {
                seen_dot = true;
                self.position += 1;
            } else if (ch == 'e' || ch == 'E') && !seen_exponent {
                seen_exponent = true;
                self.position += 1;
                if matches!(self.peek(), Some('+' | '-')) {
                    self.position += 1;
                }
            } else {
                break;
            }
        }
        let raw: String = self.chars[start..self.position].iter().collect();
        if raw.contains('_') && self.version < 6 {
            return Err("invalid decimal literal".to_string());
        }
        let text: String = raw.chars().filter(|ch| *ch != '_').collect();
        if text.is_empty() || text == "." {
            return Err("invalid number literal".to_string());
        }
        if seen_dot || seen_exponent {
            let value = text
                .parse::<f64>()
                .map_err(|_| format!("invalid float literal {text:?}"))?;
            return Ok(value::float_new(value));
        }
        match text.parse::<i64>() {
            Ok(number) => Ok(ops::int_result(number)),
            Err(_) => match text.parse::<BigInt>() {
                Ok(number) => Ok(value::bigint_new(number)),
                Err(_) => Err(format!("invalid integer literal {text:?}")),
            },
        }
    }

    fn parse_string(&mut self, raw: bool) -> Result<String, String> {
        let Some(quote) = self.advance() else {
            return Err("unterminated string literal".to_string());
        };
        let triple = self.peek() == Some(quote) && self.peek_at(1) == Some(quote);
        if triple {
            self.position += 2;
        }
        let mut text = String::new();
        let mut warned = false;
        loop {
            let Some(ch) = self.advance() else {
                return Err("unterminated string literal".to_string());
            };
            if ch == quote {
                if !triple {
                    break;
                }
                if self.peek() == Some(quote) && self.peek_at(1) == Some(quote) {
                    self.position += 2;
                    break;
                }
                text.push(ch);
                continue;
            }
            if ch == '\\' {
                self.decode_escape(&mut text, raw, &mut warned)?;
            } else {
                text.push(ch);
            }
        }
        Ok(text)
    }

<<<<<<< HEAD
    /// Decodes one escape sequence (the backslash is already consumed) into
    /// `out`. Raw literals keep the backslash verbatim; unknown escapes are
    /// preserved (like CPython) and raise the `SyntaxWarning` once per literal.
    fn decode_escape(
        &mut self,
        out: &mut String,
        raw: bool,
        warned: &mut bool,
    ) -> Result<(), String> {
        let Some(escaped) = self.advance() else {
            return Err("unterminated escape sequence".to_string());
        };
        if raw {
            out.push('\\');
            out.push(escaped);
            return Ok(());
        }
        match escaped {
            '\n' => {}
            '\r' => {
                if self.peek() == Some('\n') {
                    self.position += 1;
                }
            }
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'a' => out.push('\u{7}'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'v' => out.push('\u{b}'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            'x' => out.push(self.parse_hex_escape(2)?),
            'u' => out.push(self.parse_hex_escape(4)?),
            'U' => out.push(self.parse_hex_escape(8)?),
            '0'..='7' => {
                let mut value = escaped.to_digit(8).unwrap_or(0);
                let mut digits = 1;
                while digits < 3 {
                    match self.peek() {
                        Some(ch @ '0'..='7') => {
                            value = value * 8 + ch.to_digit(8).unwrap_or(0);
                            self.position += 1;
                            digits += 1;
                        }
                        _ => break,
                    }
                }
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            other => {
                if !*warned {
                    warn_invalid_escape(other);
                    *warned = true;
                }
                out.push('\\');
                out.push(other);
            }
        }
        Ok(())
    }

    /// The accepted `r`/`u`/`b` string prefix at the cursor: its length and
    /// the raw/bytes flags. `f`/`t`-strings are parsed by
    /// [`ExprParser::parse_format_string`].
    fn string_prefix(&self) -> Option<(usize, bool, bool)> {
        let mut length = 0usize;
        let mut raw = false;
        let mut bytes = false;
        while length < 2 {
            match self.chars.get(self.position + length).copied() {
                Some('r' | 'R') => raw = true,
                Some('b' | 'B') => bytes = true,
                Some('u' | 'U') => {}
                _ => break,
            }
            length += 1;
        }
        match self.chars.get(self.position + length).copied() {
            Some('\'' | '"') => Some((length, raw, bytes)),
            _ => None,
        }
    }

    /// Parses one string literal, plus any adjacent literals CPython
    /// concatenates, into a `str` or `bytes` constant value.
    ///
    /// Bytes literals decode escapes directly to bytes: `b'\xe2'` is the
    /// single byte `0xe2`, not the UTF-8 encoding of `U+00E2`.
    fn parse_string_constant(&mut self) -> Result<i64, String> {
        let Some((prefix_length, raw, bytes)) = self.string_prefix() else {
            return Err("expected a string literal".to_string());
        };
        self.position += prefix_length;
        if bytes {
            let mut value = self.parse_bytes_string(raw)?;
            loop {
                self.skip_ws();
                let Some((next_prefix, next_raw, next_bytes)) = self.string_prefix() else {
                    break;
                };
                if !next_bytes {
                    return Err("cannot mix bytes and non-bytes literals".to_string());
                }
                self.position += next_prefix;
                value.extend(self.parse_bytes_string(next_raw)?);
            }
            return Ok(value::bytes_new(value));
        }
        let mut text = self.parse_string(raw)?;
        loop {
            self.skip_ws();
            let Some((next_prefix, next_raw, next_bytes)) = self.string_prefix() else {
                break;
            };
            if next_bytes {
                return Err("cannot mix bytes and non-bytes literals".to_string());
            }
            self.position += next_prefix;
            text.push_str(&self.parse_string(next_raw)?);
        }
        Ok(value::str_alloc(text))
    }

    /// Parses a `b'...'` literal into raw bytes.
    fn parse_bytes_string(&mut self, raw: bool) -> Result<Vec<u8>, String> {
        let Some(quote) = self.advance() else {
            return Err("unterminated bytes literal".to_string());
        };
=======
    /// Parses an f-string literal starting at its opening quote.
    ///
    /// Only literal text and `{expression}` replacement fields are accepted;
    /// conversions and format specs are outside the runtime AST subset.
    fn parse_fstring(&mut self, quote: char) -> Result<i64, String> {
        self.position += 1;
>>>>>>> main
        let triple = self.peek() == Some(quote) && self.peek_at(1) == Some(quote);
        if triple {
            self.position += 2;
        }
<<<<<<< HEAD
        let mut bytes = Vec::new();
        let mut warned = false;
        loop {
            let Some(ch) = self.advance() else {
                return Err("unterminated bytes literal".to_string());
=======
        let mut values = Vec::new();
        let mut literal = String::new();
        loop {
            let Some(ch) = self.advance() else {
                return Err("unterminated f-string literal".to_string());
>>>>>>> main
            };
            if ch == quote {
                if !triple {
                    break;
                }
                if self.peek() == Some(quote) && self.peek_at(1) == Some(quote) {
                    self.position += 2;
                    break;
                }
<<<<<<< HEAD
                bytes.push(quote as u8);
                continue;
            }
            if ch == '\\' {
                self.decode_byte_escape(&mut bytes, raw, &mut warned)?;
            } else {
                let code = ch as u32;
                if code > 0x7f {
                    return Err("bytes can only contain ASCII literal characters".to_string());
                }
                bytes.push(code as u8);
            }
        }
        Ok(bytes)
    }

    /// Decodes one escape sequence inside a bytes literal, pushing raw bytes.
    fn decode_byte_escape(
        &mut self,
        out: &mut Vec<u8>,
        raw: bool,
        warned: &mut bool,
    ) -> Result<(), String> {
        let Some(escaped) = self.advance() else {
            return Err("unterminated escape sequence".to_string());
        };
        if raw {
            out.push(b'\\');
            out.push(escaped as u8);
            return Ok(());
        }
        match escaped {
            '\n' => {}
            '\r' => {
                if self.peek() == Some('\n') {
                    self.position += 1;
                }
            }
            'n' => out.push(b'\n'),
            'r' => out.push(b'\r'),
            't' => out.push(b'\t'),
            'a' => out.push(0x07),
            'b' => out.push(0x08),
            'f' => out.push(0x0c),
            'v' => out.push(0x0b),
            '\\' => out.push(b'\\'),
            '\'' => out.push(b'\''),
            '"' => out.push(b'"'),
            'x' => {
                let start = self.position;
                for _ in 0..2 {
                    match self.peek() {
                        Some(ch) if ch.is_ascii_hexdigit() => self.position += 1,
                        _ => return Err("invalid hexadecimal escape".to_string()),
                    }
                }
                let text: String = self.chars[start..self.position].iter().collect();
                let code = u32::from_str_radix(&text, 16)
                    .map_err(|_| "invalid escape".to_string())?;
                out.push(code as u8);
            }
            '0'..='7' => {
                let mut value = escaped.to_digit(8).unwrap_or(0);
                let mut digits = 1;
                while digits < 3 {
                    match self.peek() {
                        Some(ch @ '0'..='7') => {
                            value = value * 8 + ch.to_digit(8).unwrap_or(0);
                            self.position += 1;
                            digits += 1;
                        }
                        _ => break,
                    }
                }
                if value > 0xff && !*warned {
                    warn_invalid_octal_escape(value);
                    *warned = true;
                }
                out.push((value & 0xff) as u8);
            }
            other => {
                if !*warned {
                    warn_invalid_escape(other);
                    *warned = true;
                }
                out.push(b'\\');
                out.push(other as u8);
            }
        }
        Ok(())
=======
                literal.push(ch);
                continue;
            }
            if ch == '\\' {
                literal.push(ch);
                if let Some(escaped) = self.advance() {
                    literal.push(escaped);
                }
                continue;
            }
            if ch == '{' {
                if self.peek() == Some('{') {
                    self.position += 1;
                    literal.push('{');
                    continue;
                }
                if !literal.is_empty() {
                    let text = std::mem::take(&mut literal);
                    values.push(build_node("Constant", &[value::str_alloc(text)], &[]));
                }
                let mut expression_text = String::new();
                let mut depth = 1i32;
                let mut inner_quote: Option<char> = None;
                loop {
                    let Some(inner) = self.advance() else {
                        return Err("unterminated f-string expression".to_string());
                    };
                    if let Some(active) = inner_quote {
                        expression_text.push(inner);
                        if inner == active {
                            inner_quote = None;
                        }
                        continue;
                    }
                    match inner {
                        '\'' | '"' => {
                            inner_quote = Some(inner);
                            expression_text.push(inner);
                        }
                        '(' | '[' | '{' => {
                            depth += 1;
                            expression_text.push(inner);
                        }
                        ')' | ']' | '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                            expression_text.push(inner);
                        }
                        _ => expression_text.push(inner),
                    }
                }
                let mut parser = ExprParser::new_with_version(&expression_text, self.version);
                let expression = parser.parse_eval()?;
                values.push(build_node(
                    "FormattedValue",
                    &[expression, ops::int_result(-1), NONE],
                    &[],
                ));
                continue;
            }
            if ch == '}' {
                if self.peek() == Some('}') {
                    self.position += 1;
                }
                literal.push('}');
                continue;
            }
            literal.push(ch);
        }
        if !literal.is_empty() {
            values.push(build_node("Constant", &[value::str_alloc(literal)], &[]));
        }
        Ok(build_node("JoinedStr", &[value::list_new(values)], &[]))
>>>>>>> main
    }

    fn parse_hex_escape(&mut self, digits: usize) -> Result<char, String> {
        let start = self.position;
        for _ in 0..digits {
            match self.peek() {
                Some(ch) if ch.is_ascii_hexdigit() => self.position += 1,
                _ => return Err("invalid hexadecimal escape".to_string()),
            }
        }
        let text: String = self.chars[start..self.position].iter().collect();
        let code = u32::from_str_radix(&text, 16).map_err(|_| "invalid escape".to_string())?;
        value::code_to_storage_char(code).ok_or_else(|| "invalid escape code point".to_string())
    }

    /// The `f`/`t` string prefix at the cursor: its character length, whether
    /// it is raw and whether it starts a template string. A lone `r`/`u`/`b`
    /// prefix is a plain string literal, not a format string.
    fn format_string_prefix(&self) -> Option<(usize, bool, bool)> {
        let mut length = 0usize;
        let mut raw = false;
        let mut format = false;
        let mut template = false;
        while length < 2 {
            match self.chars.get(self.position + length).copied() {
                Some('r' | 'R') => raw = true,
                Some('f' | 'F') => format = true,
                Some('t' | 'T') => template = true,
                _ => break,
            }
            length += 1;
        }
        if !(format || template) {
            return None;
        }
        match self.chars.get(self.position + length).copied() {
            Some('\'' | '"') => Some((length, raw, template)),
            _ => None,
        }
    }

    /// Parses an f-string or t-string literal (CPython 3.14 grammar: nested
    /// replacement fields, conversions, format specs and PEP 701 quotes).
    fn parse_format_string(&mut self) -> Result<i64, String> {
        let Some((prefix_length, raw, template)) = self.format_string_prefix() else {
            return Err("expected an f-string literal".to_string());
        };
        self.position += prefix_length;
        let Some(quote) = self.advance() else {
            return Err("unterminated f-string literal".to_string());
        };
        let triple = self.peek() == Some(quote) && self.peek_at(1) == Some(quote);
        if triple {
            self.position += 2;
        }
        let mut values = Vec::new();
        let mut literal = String::new();
        let mut literal_start: Option<usize> = None;
        let mut warned = false;
        loop {
            let index = self.position;
            let Some(ch) = self.advance() else {
                return Err("unterminated f-string literal".to_string());
            };
            if ch == quote {
                if !triple {
                    self.flush_format_literal(&mut values, &mut literal, &mut literal_start, index);
                    break;
                }
                if self.peek() == Some(quote) && self.peek_at(1) == Some(quote) {
                    self.flush_format_literal(&mut values, &mut literal, &mut literal_start, index);
                    self.position += 2;
                    break;
                }
            }
            match ch {
                '\\' => {
                    if literal_start.is_none() {
                        literal_start = Some(index);
                    }
                    self.decode_escape(&mut literal, raw, &mut warned)?;
                }
                '{' => {
                    if self.peek() == Some('{') {
                        if literal_start.is_none() {
                            literal_start = Some(index);
                        }
                        self.position += 1;
                        literal.push('{');
                        continue;
                    }
                    self.flush_format_literal(&mut values, &mut literal, &mut literal_start, index);
                    warned = false;
                    self.parse_interpolation(&mut values, template, raw, index)?;
                }
                '}' => {
                    if literal_start.is_none() {
                        literal_start = Some(index);
                    }
                    if self.peek() == Some('}') {
                        self.position += 1;
                    }
                    literal.push('}');
                }
                _ => {
                    if literal_start.is_none() {
                        literal_start = Some(index);
                    }
                    literal.push(ch);
                }
            }
        }
        self.flush_format_literal(&mut values, &mut literal, &mut literal_start, self.position);
        let name = if template { "TemplateStr" } else { "JoinedStr" };
        Ok(build_node(name, &[value::list_new(values)], &[]))
    }

    /// Moves the accumulated f-string literal text into a `Constant` node,
    /// recording the span between its first character and `end`.
    fn flush_format_literal(
        &self,
        values: &mut Vec<i64>,
        literal: &mut String,
        start: &mut Option<usize>,
        end: usize,
    ) {
        if literal.is_empty() {
            *start = None;
            return;
        }
        let text = std::mem::take(literal);
        let node = build_node("Constant", &[value::str_alloc(text)], &[]);
        if let Some(first) = *start {
            self.apply_span(node, first, end);
        }
        *start = None;
        values.push(node);
    }

    /// Parses one replacement field after its opening `{` (at `span_start`),
    /// appending the optional debug constant and the
    /// `FormattedValue`/`Interpolation` node to `values`. The field's closing
    /// `}` is consumed.
    fn parse_interpolation(
        &mut self,
        values: &mut Vec<i64>,
        template: bool,
        raw: bool,
        span_start: usize,
    ) -> Result<(), String> {
        let start = self.position;
        let mut depth = 0i32;
        let mut expression_end = None;
        let mut marker = None;
        while let Some(ch) = self.peek() {
            match ch {
                '\'' | '"' => self.skip_quoted_string()?,
                '#' => {
                    while let Some(inner) = self.advance() {
                        if inner == '\n' {
                            break;
                        }
                    }
                }
                '(' | '[' | '{' => {
                    depth += 1;
                    self.position += 1;
                }
                ')' | ']' => {
                    depth = (depth - 1).max(0);
                    self.position += 1;
                }
                '}' => {
                    if depth == 0 {
                        expression_end = Some(self.position);
                        break;
                    }
                    depth -= 1;
                    self.position += 1;
                }
                '!' if depth == 0 => {
                    if self.peek_at(1) == Some('=') {
                        self.position += 1;
                        continue;
                    }
                    expression_end = Some(self.position);
                    marker = Some('!');
                    break;
                }
                ':' if depth == 0 => {
                    expression_end = Some(self.position);
                    marker = Some(':');
                    break;
                }
                '=' if depth == 0 => {
                    let mut look = self.position + 1;
                    while matches!(
                        self.chars.get(look).copied(),
                        Some(' ' | '\t' | '\n' | '\r')
                    ) {
                        look += 1;
                    }
                    if matches!(self.chars.get(look).copied(), Some('!' | ':' | '}')) {
                        expression_end = Some(self.position);
                        marker = Some('=');
                        break;
                    }
                    self.position += 1;
                }
                _ => self.position += 1,
            }
        }
        let Some(end) = expression_end else {
            return Err("f-string: expecting '}'".to_string());
        };
        let expression_source: String = self.chars[start..end].iter().collect();
        if expression_source.trim().is_empty() {
            return Err("f-string: valid expression required before '}'".to_string());
        }
        let nested_positions = self
            .positions
            .get(start..=end)
            .map(|slice| slice.to_vec())
            .unwrap_or_else(|| text_positions(&expression_source, 1, 0));
        let mut parser = ExprParser::with_positions(&expression_source, nested_positions);
        let expression = parser.parse_eval()?;
        let mut debug_constant = None;
        let mut conversion = -1i64;
        let mut format_spec = NONE;
        match marker {
            Some('=') => {
                self.position += 1;
                let mut text = expression_source.clone();
                text.push('=');
                while matches!(self.peek(), Some(' ' | '\t')) {
                    text.push(self.advance().unwrap_or(' '));
                }
                let debug = build_node("Constant", &[value::str_alloc(text)], &[]);
                self.apply_span(debug, start, self.position);
                debug_constant = Some(debug);
                self.parse_interpolation_suffix(&mut conversion, &mut format_spec, raw)?;
                if conversion == -1 && format_spec == NONE {
                    conversion = i64::from('r' as u32);
                }
            }
            Some('!') | Some(':') => {
                if marker == Some('!') {
                    self.parse_conversion(&mut conversion)?;
                }
                if self.peek() == Some(':') {
                    let spec_start = self.position;
                    self.position += 1;
                    format_spec = self.parse_format_spec(raw, spec_start)?;
                } else if self.peek() == Some('}') {
                    self.position += 1;
                } else {
                    return Err("f-string: expecting '}'".to_string());
                }
            }
            _ => {
                if self.peek() != Some('}') {
                    return Err("f-string: expecting '}'".to_string());
                }
                self.position += 1;
            }
        }
        if let Some(debug) = debug_constant {
            values.push(debug);
        }
        let conversion = ops::int_result(conversion);
        let node = if template {
            let text = value::str_alloc(expression_source);
            build_node(
                "Interpolation",
                &[expression, text, conversion, format_spec],
                &[],
            )
        } else {
            build_node(
                "FormattedValue",
                &[expression, conversion, format_spec],
                &[],
            )
        };
        self.apply_span(node, span_start, self.position);
        values.push(node);
        Ok(())
    }

    /// Parses `!conversion` (if present) and an optional format spec,
    /// consuming the field's closing `}`.
    fn parse_interpolation_suffix(
        &mut self,
        conversion: &mut i64,
        format_spec: &mut i64,
        raw: bool,
    ) -> Result<(), String> {
        if self.peek() == Some('!') {
            self.parse_conversion(conversion)?;
        }
        if self.peek() == Some(':') {
            let spec_start = self.position;
            self.position += 1;
            *format_spec = self.parse_format_spec(raw, spec_start)?;
        } else if self.peek() == Some('}') {
            self.position += 1;
        } else {
            return Err("f-string: expecting '}'".to_string());
        }
        Ok(())
    }

    fn parse_conversion(&mut self, conversion: &mut i64) -> Result<(), String> {
        if self.peek() != Some('!') {
            return Err("f-string: expecting conversion".to_string());
        }
        self.position += 1;
        let Some(flag) = self.advance() else {
            return Err("f-string: expecting conversion".to_string());
        };
        if !matches!(flag, 's' | 'r' | 'a') {
            return Err("f-string: invalid conversion character".to_string());
        }
        *conversion = i64::from(flag as u32);
        Ok(())
    }

    /// Parses a format spec (after `:` at `span_start`), returning its
    /// `JoinedStr` node and consuming the enclosing field's closing `}`.
    fn parse_format_spec(&mut self, raw: bool, span_start: usize) -> Result<i64, String> {
        let mut values = Vec::new();
        let mut literal = String::new();
        let mut literal_start: Option<usize> = None;
        let mut warned = false;
        let spec_end;
        loop {
            let index = self.position;
            let Some(ch) = self.advance() else {
                return Err("f-string: expecting '}'".to_string());
            };
            match ch {
                '}' => {
                    spec_end = index;
                    self.flush_format_literal(&mut values, &mut literal, &mut literal_start, index);
                    break;
                }
                '{' => {
                    self.flush_format_literal(&mut values, &mut literal, &mut literal_start, index);
                    warned = false;
                    self.parse_interpolation(&mut values, false, raw, index)?;
                }
                '\\' => {
                    if literal_start.is_none() {
                        literal_start = Some(index);
                    }
                    self.decode_escape(&mut literal, raw, &mut warned)?;
                }
                _ => {
                    if literal_start.is_none() {
                        literal_start = Some(index);
                    }
                    literal.push(ch);
                }
            }
        }
        self.flush_format_literal(&mut values, &mut literal, &mut literal_start, spec_end);
        let node = build_node("JoinedStr", &[value::list_new(values)], &[]);
        self.apply_span(node, span_start, spec_end);
        Ok(node)
    }

    /// Skips one string literal inside a replacement-field expression. Handles
    /// escapes, triple quotes and PEP 701 same-quote nesting.
    fn skip_quoted_string(&mut self) -> Result<(), String> {
        let Some(quote) = self.advance() else {
            return Err("unterminated string literal".to_string());
        };
        let triple = self.peek() == Some(quote) && self.peek_at(1) == Some(quote);
        if triple {
            self.position += 2;
        }
        loop {
            let Some(ch) = self.advance() else {
                return Err("unterminated string literal in f-string expression".to_string());
            };
            if ch == '\\' {
                if self.advance().is_none() {
                    return Err("unterminated escape sequence".to_string());
                }
                continue;
            }
            if ch == quote {
                if !triple {
                    return Ok(());
                }
                if self.peek() == Some(quote) && self.peek_at(1) == Some(quote) {
                    self.position += 2;
                    return Ok(());
                }
            }
        }
    }
}

/// Emits CPython's `SyntaxWarning` for an escape sequence a future version
/// will reject, e.g. `"\ "`.
fn warn_invalid_escape(escaped: char) {
    let mut sequence = String::with_capacity(2);
    sequence.push('\\');
    sequence.push(escaped);
    let mut doubled = String::with_capacity(3);
    doubled.push('\\');
    doubled.push('\\');
    doubled.push(escaped);
    let message = format!(
        "\"{sequence}\" is an invalid escape sequence. Such sequences will not work in the future. \
         Did you mean \"{doubled}\"? A raw string is also an option."
    );
    let _ = crate::modules::warnings::warn_category(&message, crate::exc::SYNTAX_WARNING);
}

/// Emits CPython's `SyntaxWarning` for an octal escape above `0o377` in a
/// bytes literal (the value wraps to one byte in current versions).
fn warn_invalid_octal_escape(value: u32) {
    let sequence = format!("\\{value:o}");
    let doubled = format!("\\\\{value:o}");
    let message = format!(
        "\"{sequence}\" is an invalid octal escape sequence. Such sequences will not work in the future. \
         Did you mean \"{doubled}\"? A raw string is also an option."
    );
    let _ = crate::modules::warnings::warn_category(&message, crate::exc::SYNTAX_WARNING);
}

/// Whether `name` before a quote spells an f-string prefix (`f`, `rf`, ...).
fn is_fstring_prefix(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.is_empty()
        && lower.contains('f')
        && lower
            .chars()
            .all(|ch| matches!(ch, 'r' | 'b' | 'u' | 'f'))
}

// ---------------------------------------------------------------------------
// ast.unparse
// ---------------------------------------------------------------------------

const PREC_NAMED: u8 = 1;
const PREC_TUPLE: u8 = 2;
const PREC_YIELD: u8 = 3;
const PREC_TEST: u8 = 4;
const PREC_OR: u8 = 5;
const PREC_AND: u8 = 6;
const PREC_NOT: u8 = 7;
const PREC_CMP: u8 = 8;
const PREC_BOR: u8 = 9;
const PREC_BXOR: u8 = 10;
const PREC_BAND: u8 = 11;
const PREC_SHIFT: u8 = 12;
const PREC_SUM: u8 = 13;
const PREC_TERM: u8 = 14;
const PREC_FACTOR: u8 = 15;
const PREC_POWER: u8 = 16;
const PREC_AWAIT: u8 = 17;
const PREC_ATOM: u8 = 18;

/// Quote spellings in CPython's `_ALL_QUOTES` order.
const QUOTE_ALL: [&str; 4] = ["'", "\"", "\"\"\"", "'''"];
/// Triple-quote spellings in CPython's `_MULTI_QUOTES` order.
const QUOTE_MULTI: [&str; 2] = ["\"\"\"", "'''"];

fn unparse(args: &[i64]) -> i64 {
    let Some(node) = args.first().copied() else {
        return type_error("unparse() missing required argument 'node'");
    };
    if !is_ast_instance(node) {
        return type_error(&format!(
            "unparse() argument must be an AST node, not {}",
            value::type_name(node)
        ));
    }
    match render(node, PREC_TEST) {
        Ok(text) => value::str_alloc(text),
        // A bare interpolation is a template part, not an expression: like
        // CPython's unparser it is rejected as unimplemented rather than as a
        // value error.
        Err(message) if node_name(node) == Some("Interpolation") => {
            exc::raise_with_message(NOT_IMPLEMENTED_ERROR, &message)
        }
        Err(message) => exc::raise_with_message(VALUE_ERROR, &message),
    }
}

fn is_ast_instance(value_arg: i64) -> bool {
    let Some(class) = value::instance_class_value(value_arg) else {
        return false;
    };
    ast_class_handle().is_some_and(|ast| value::is_subclass_of(class, ast))
}

fn node_name(node: i64) -> Option<&'static str> {
    let class = value::instance_class_value(node)?;
    value::class_display_name(class)
}

fn field(node: i64, name: &str) -> i64 {
    value::instance_attr(node, name).unwrap_or(NONE)
}

fn render(node: i64, min_precedence: u8) -> Result<String, String> {
    let (text, precedence) = render_inner(node)?;
    // `Module`/`Expression` and statements report precedence 0: they are
    // rendered in a statement/list context, so the unparse entry point never
    // adds surrounding parentheses even though it renders at `PREC_TEST`.
    if precedence != 0 && precedence < min_precedence {
        Ok(format!("({text})"))
    } else {
        Ok(text)
    }
}

fn render_inner(node: i64) -> Result<(String, u8), String> {
    let Some(name) = node_name(node) else {
        return Err(format!(
            "ast.unparse() cannot render {}",
            value::type_name(node)
        ));
    };
    let result = match name {
        "Expression" => (render(field(node, "body"), PREC_TEST)?, 0),
        "Module" => (render_module_body(node)?, 0),
        "Interactive" => (render_interactive_body(node)?, 0),
        "FunctionType" => (render_function_type(node)?, PREC_TEST),
        "Expr" => (render(field(node, "value"), PREC_YIELD)?, 0),
        "Name" => match value::as_str(field(node, "id")) {
            Some(id) => (id.to_string(), PREC_ATOM),
            None => return Err("ast.Name is missing its id".to_string()),
        },
        "Constant" => (render_constant(node), PREC_ATOM),
        "Attribute" => {
            let value_node = field(node, "value");
            let value_text = render(value_node, PREC_ATOM)?;
            let Some(attr) = value::as_str(field(node, "attr")) else {
                return Err("ast.Attribute is missing its attr".to_string());
            };
            // `3 .__abs__()` — an integer literal followed by `.` would be
            // tokenized as a float, so CPython inserts a space.
            let integer_literal = node_name(value_node) == Some("Constant")
                && matches!(
                    value::type_name(field(value_node, "value")),
                    "int" | "bool"
                );
            let separator = if integer_literal { " ." } else { "." };
            (format!("{value_text}{separator}{attr}"), PREC_ATOM)
        }
        "Subscript" => {
            let value_text = render(field(node, "value"), PREC_ATOM)?;
            let slice = field(node, "slice");
            let slice_text = match node_name(slice) {
                Some("Slice") => render_slice(slice)?,
                Some("Tuple") => {
                    let elts = value::as_list(field(slice, "elts")).unwrap_or(&[]);
                    if elts.is_empty() {
                        "()".to_string()
                    } else {
                        render_tuple_items(elts)?
                    }
                }
                _ => render(slice, PREC_TEST)?,
            };
            (format!("{value_text}[{slice_text}]"), PREC_ATOM)
        }
        "Call" => {
            let function = render(field(node, "func"), PREC_ATOM)?;
            let mut parts = Vec::new();
            for argument in value::as_list(field(node, "args")).unwrap_or(&[]) {
                parts.push(render(*argument, PREC_TEST)?);
            }
            for keyword in value::as_list(field(node, "keywords")).unwrap_or(&[]) {
                parts.push(render_keyword(*keyword)?);
            }
            (format!("{function}({})", parts.join(", ")), PREC_ATOM)
        }
        "keyword" => return Err("ast.keyword cannot be rendered outside a call".to_string()),
        "Tuple" | "List" | "Set" => render_sequence(name, node)?,
        "ListComp" | "SetComp" | "GeneratorExp" => render_comprehension_node(node)?,
        "DictComp" => render_dict_comprehension(node)?,
        "Dict" => render_dict(node)?,
        "Slice" => (render_slice(node)?, PREC_TEST),
        "Starred" => (
            format!("*{}", render(field(node, "value"), PREC_BOR)?),
            PREC_FACTOR,
        ),
        "BinOp" => render_binop(node)?,
        "UnaryOp" => render_unary(node)?,
        "BoolOp" => render_boolop(node)?,
        "Compare" => render_compare(node)?,
        "Lambda" => {
            let arguments = render_arguments(field(node, "args"))?;
            let body = render(field(node, "body"), PREC_TEST)?;
            let header = if arguments.is_empty() {
                "lambda:".to_string()
            } else {
                format!("lambda {arguments}:")
            };
            (format!("{header} {body}"), PREC_TEST)
        }
        "IfExp" => {
            let test = render(field(node, "test"), PREC_OR)?;
            let body = render(field(node, "body"), PREC_OR)?;
            let orelse = render(field(node, "orelse"), PREC_TEST)?;
            (format!("{body} if {test} else {orelse}"), PREC_TEST)
        }
        "NamedExpr" => {
            let target = render(field(node, "target"), PREC_ATOM)?;
            let value = render(field(node, "value"), PREC_ATOM)?;
            (format!("{target} := {value}"), PREC_NAMED)
        }
        "Yield" => {
            let value = field(node, "value");
            let text = if value == NONE {
                "yield".to_string()
            } else {
                format!("yield {}", render(value, PREC_ATOM)?)
            };
            (text, PREC_YIELD)
        }
        "YieldFrom" => {
            let value = field(node, "value");
            if value == NONE {
                return Err("Node can't be used without a value attribute.".to_string());
            }
            (
                format!("yield from {}", render(value, PREC_ATOM)?),
                PREC_YIELD,
            )
        }
        "Await" => (
            format!("await {}", render(field(node, "value"), PREC_ATOM)?),
            PREC_AWAIT,
        ),
        "JoinedStr" => write_format_string(node, "f")?,
        "TemplateStr" => write_format_string(node, "t")?,
        "FormattedValue" => (render_interpolation_text(node, false)?, PREC_ATOM),
        "Interpolation" => {
            return Err(
                "ast.Interpolation cannot be rendered outside a template string".to_string(),
            )
        }
        "FunctionDef" | "AsyncFunctionDef" | "ClassDef" | "Delete" | "Pass" | "Return"
        | "If" | "For" | "AsyncFor" | "While" | "With" | "AsyncWith" | "Try" | "TryStar"
        | "Raise" | "Assert" | "Import" | "ImportFrom" | "Assign" | "AugAssign"
        | "AnnAssign" | "Global" | "Nonlocal" | "Break" | "Continue" | "TypeAlias"
        | "Match" => (render_statement(node)?, 0),
        other => {
            return Err(format!(
                "ast.unparse() does not support the '{other}' node in Hydro"
            ))
        }
    };
    Ok(result)
}

/// Renders a constant's value the way CPython's unparser does: non-finite
/// floats/complex values are rewritten to overflowing decimal literals so the
/// result parses back to the same `float`/`complex` constant instead of a
/// `Name` (`inf`/`nan`) or an unrepresentable literal.
fn render_constant(node: i64) -> String {
    let item = field(node, "value");
    if item == crate::modules::module_get_by_name("builtins", "Ellipsis") {
        return "...".to_string();
    }
    let text = value::repr(item);
    if matches!(value::type_name(item), "float" | "complex") {
        text.replace("inf", "1e1000")
            .replace("nan", "(1e1000-1e1000)")
    } else {
        text
    }
}

/// Indents every structural line of `text` by one four-space level.
///
/// Lines inside a triple-quoted string literal are left untouched: their
/// contents are data, not layout, and CPython's unparser never re-indents
/// them.
fn indent_all(text: &str) -> String {
    let mut out = String::new();
    let mut triple: Option<char> = None;
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if triple.is_none() {
            out.push_str("    ");
        }
        let chars: Vec<char> = line.chars().collect();
        let mut cursor = 0usize;
        while cursor < chars.len() {
            let ch = chars[cursor];
            if let Some(active) = triple {
                if ch == '\\' {
                    cursor += 2;
                    continue;
                }
                if ch == active
                    && chars.get(cursor + 1) == Some(&active)
                    && chars.get(cursor + 2) == Some(&active)
                {
                    triple = None;
                    cursor += 3;
                    continue;
                }
                cursor += 1;
                continue;
            }
            match ch {
                '\'' | '"' => {
                    if chars.get(cursor + 1) == Some(&ch)
                        && chars.get(cursor + 2) == Some(&ch)
                    {
                        triple = Some(ch);
                        cursor += 3;
                    } else {
                        // A single-quoted string cannot contain a raw newline,
                        // so skip to its end on this line.
                        cursor += 1;
                        while cursor < chars.len() {
                            let inner = chars[cursor];
                            if inner == '\\' {
                                cursor += 2;
                                continue;
                            }
                            cursor += 1;
                            if inner == ch {
                                break;
                            }
                        }
                    }
                }
                _ => cursor += 1,
            }
        }
        out.push_str(line);
    }
    out
}

/// Whether a node is one of the definitions CPython's unparser always
/// separates from preceding output with a blank line.
fn definition_statement(node: i64) -> bool {
    matches!(
        node_name(node),
        Some("FunctionDef" | "AsyncFunctionDef" | "ClassDef")
    )
}

/// Whether a statement owns a suite (so interactive top-level statements
/// cannot be separated by a semicolon).
fn compound_statement(node: i64) -> bool {
    matches!(
        node_name(node),
        Some(
            "FunctionDef"
                | "AsyncFunctionDef"
                | "ClassDef"
                | "If"
                | "For"
                | "AsyncFor"
                | "While"
                | "With"
                | "AsyncWith"
                | "Try"
                | "TryStar"
                | "Match"
        )
    )
}

/// Joins rendered statements. `parts` carries each statement's text and
/// whether CPython prefixes it with a blank line; `parent_prefix` is true when
/// the caller already wrote a block/`else` header, so a leading blank line is
/// still emitted for a definition.
fn join_statement_parts(parts: &[(String, bool)], parent_prefix: bool) -> String {
    let mut out = String::new();
    for (index, (text, blank)) in parts.iter().enumerate() {
        if index == 0 {
            if parent_prefix && *blank {
                out.push('\n');
            }
        } else {
            out.push('\n');
            if *blank {
                out.push('\n');
            }
        }
        out.push_str(text);
    }
    out
}

/// Renders a statement list (no docstring handling) at one indentation level.
fn render_statements(statements: &[i64]) -> Result<String, String> {
    if statements.is_empty() {
        return Ok("    pass".to_string());
    }
    let mut parts = Vec::with_capacity(statements.len());
    for statement in statements {
        parts.push((
            indent_all(&render_statement(*statement)?),
            definition_statement(*statement),
        ));
    }
    Ok(join_statement_parts(&parts, true))
}

/// Renders one statement, used for module bodies and nested suites.
fn render_statement(node: i64) -> Result<String, String> {
    let Some(name) = node_name(node) else {
        return Err("statement is not an AST node".to_string());
    };
    match name {
        "Expr" => render(field(node, "value"), PREC_YIELD),
        "Pass" => Ok("pass".to_string()),
        "Break" => Ok("break".to_string()),
        "Continue" => Ok("continue".to_string()),
        "Return" => {
            let value = field(node, "value");
            if value == NONE {
                Ok("return".to_string())
            } else {
                Ok(format!("return {}", render(value, PREC_TEST)?))
            }
        }
        "Delete" => {
            let mut parts = Vec::new();
            for target in value::as_list(field(node, "targets")).unwrap_or(&[]) {
                parts.push(render(*target, PREC_TEST)?);
            }
            Ok(format!("del {}", parts.join(", ")))
        }
        "Assign" => {
            let mut parts = Vec::new();
            for target in value::as_list(field(node, "targets")).unwrap_or(&[]) {
                parts.push(render(*target, PREC_TUPLE)?);
            }
            let value = render(field(node, "value"), PREC_TEST)?;
            let mut text = format!("{} = {value}", parts.join(" = "));
            text.push_str(&type_comment_suffix(node)?);
            Ok(text)
        }
        "AugAssign" => {
            let (symbol, _) = operator_symbol(field(node, "op"))?;
            Ok(format!(
                "{} {symbol}= {}",
                render(field(node, "target"), PREC_TEST)?,
                render(field(node, "value"), PREC_TEST)?
            ))
        }
        "AnnAssign" => {
            let target = field(node, "target");
            let target_text = render(target, PREC_TEST)?;
            let simple = field(node, "simple") == TRUE;
            let target_text = if !simple && node_name(target) == Some("Name") {
                format!("({target_text})")
            } else {
                target_text
            };
            let mut text = format!(
                "{target_text}: {}",
                render(field(node, "annotation"), PREC_TEST)?
            );
            let initial = field(node, "value");
            if initial != NONE {
                text.push_str(" = ");
                text.push_str(&render(initial, PREC_TEST)?);
            }
            Ok(text)
        }
        "Import" => {
            let mut parts = Vec::new();
            for alias in value::as_list(field(node, "names")).unwrap_or(&[]) {
                parts.push(render_alias(*alias)?);
            }
            Ok(format!("import {}", parts.join(", ")))
        }
        "ImportFrom" => {
            let mut text = String::from("from ");
            if let Some(level) = value::as_integer(field(node, "level")) {
                for _ in 0..level {
                    text.push('.');
                }
            }
            if let Some(module) = value::as_str(field(node, "module")) {
                text.push_str(module);
            }
            text.push_str(" import ");
            let mut parts = Vec::new();
            for alias in value::as_list(field(node, "names")).unwrap_or(&[]) {
                parts.push(render_alias(*alias)?);
            }
            text.push_str(&parts.join(", "));
            Ok(text)
        }
        "Global" | "Nonlocal" => {
            let keyword = if name == "Global" { "global" } else { "nonlocal" };
            let mut parts = Vec::new();
            for item in value::as_list(field(node, "names")).unwrap_or(&[]) {
                if let Some(item) = value::as_str(*item) {
                    parts.push(item.to_string());
                }
            }
            Ok(format!("{keyword} {}", parts.join(", ")))
        }
        "Raise" => {
            let exc = field(node, "exc");
            if exc == NONE {
                if field(node, "cause") != NONE {
                    return Err("Node can't use cause without an exception.".to_string());
                }
                return Ok("raise".to_string());
            }
            let mut text = format!("raise {}", render(exc, PREC_TEST)?);
            let cause = field(node, "cause");
            if cause != NONE {
                text.push_str(" from ");
                text.push_str(&render(cause, PREC_TEST)?);
            }
            Ok(text)
        }
        "Assert" => {
            let mut text = format!("assert {}", render(field(node, "test"), PREC_TEST)?);
            let message = field(node, "msg");
            if message != NONE {
                text.push_str(", ");
                text.push_str(&render(message, PREC_TEST)?);
            }
            Ok(text)
        }
        "If" => render_if(node),
        "For" => render_for(node, false),
        "AsyncFor" => render_for(node, true),
        "While" => {
            let mut text = format!(
                "while {}:\n{}",
                render(field(node, "test"), PREC_TEST)?,
                render_body(node)?
            );
            let orelse = value::as_list(field(node, "orelse")).unwrap_or(&[]);
            if !orelse.is_empty() {
                text.push_str("\nelse:\n");
                text.push_str(&render_statements(orelse)?);
            }
            Ok(text)
        }
        "With" => render_with(node, false),
        "AsyncWith" => render_with(node, true),
        "Try" => render_try(node, false),
        "TryStar" => render_try(node, true),
        "TypeAlias" => {
            let mut text = String::from("type ");
            text.push_str(&render(field(node, "name"), PREC_TEST)?);
            text.push_str(&render_type_params(node)?);
            text.push_str(" = ");
            text.push_str(&render(field(node, "value"), PREC_TEST)?);
            Ok(text)
        }
        "Match" => render_match(node),
        "FunctionDef" => render_function(node, false),
        "AsyncFunctionDef" => render_function(node, true),
        "ClassDef" => render_class(node),
        other => Err(format!(
            "ast.unparse() does not support the '{other}' node in Hydro"
        )),
    }
}

fn render_alias(node: i64) -> Result<String, String> {
    let Some(name) = value::as_str(field(node, "name")) else {
        return Err("ast.alias is missing its name".to_string());
    };
    let mut text = name.to_string();
    if let Some(asname) = value::as_str(field(node, "asname")) {
        text.push_str(" as ");
        text.push_str(asname);
    }
    Ok(text)
}

fn type_comment_suffix(node: i64) -> Result<String, String> {
    match value::as_str(field(node, "type_comment")) {
        Some(comment) => Ok(format!(" # type: {comment}")),
        None => Ok(String::new()),
    }
}

fn render_if(node: i64) -> Result<String, String> {
    let mut text = format!(
        "if {}:\n{}",
        render(field(node, "test"), PREC_TEST)?,
        render_body(node)?
    );
    let mut current = node;
    loop {
        let orelse = value::as_list(field(current, "orelse")).unwrap_or(&[]);
        if orelse.len() == 1 && node_name(orelse[0]) == Some("If") {
            current = orelse[0];
            text.push_str("\nelif ");
            text.push_str(&render(field(current, "test"), PREC_TEST)?);
            text.push_str(":\n");
            text.push_str(&render_body(current)?);
            continue;
        }
        if !orelse.is_empty() {
            text.push_str("\nelse:\n");
            text.push_str(&render_statements(orelse)?);
        }
        break;
    }
    Ok(text)
}

fn render_for(node: i64, is_async: bool) -> Result<String, String> {
    let mut text = if is_async {
        String::from("async for ")
    } else {
        String::from("for ")
    };
    text.push_str(&render(field(node, "target"), PREC_TUPLE)?);
    text.push_str(" in ");
    text.push_str(&render(field(node, "iter"), PREC_TEST)?);
    text.push(':');
    text.push_str(&type_comment_suffix(node)?);
    text.push('\n');
    text.push_str(&render_body(node)?);
    let orelse = value::as_list(field(node, "orelse")).unwrap_or(&[]);
    if !orelse.is_empty() {
        text.push_str("\nelse:\n");
        text.push_str(&render_statements(orelse)?);
    }
    Ok(text)
}

fn render_with(node: i64, is_async: bool) -> Result<String, String> {
    let mut text = if is_async {
        String::from("async with ")
    } else {
        String::from("with ")
    };
    let mut items = Vec::new();
    for item in value::as_list(field(node, "items")).unwrap_or(&[]) {
        let Some(kind) = node_name(*item) else {
            return Err("ast.withitem is not an AST node".to_string());
        };
        if kind != "withitem" {
            return Err("ast.With expects withitem entries".to_string());
        }
        let mut entry = render(field(*item, "context_expr"), PREC_TEST)?;
        let optional = field(*item, "optional_vars");
        if optional != NONE {
            entry.push_str(" as ");
            entry.push_str(&render(optional, PREC_TEST)?);
        }
        items.push(entry);
    }
    text.push_str(&items.join(", "));
    text.push(':');
    text.push_str(&type_comment_suffix(node)?);
    text.push('\n');
    text.push_str(&render_body(node)?);
    Ok(text)
}

fn render_try(node: i64, is_star: bool) -> Result<String, String> {
    let mut text = format!("try:\n{}", render_body(node)?);
    for handler in value::as_list(field(node, "handlers")).unwrap_or(&[]) {
        let Some(kind) = node_name(*handler) else {
            return Err("ast.ExceptHandler is not an AST node".to_string());
        };
        if kind != "ExceptHandler" {
            return Err("ast.Try expects ExceptHandler entries".to_string());
        }
        text.push_str(if is_star { "\nexcept*" } else { "\nexcept" });
        let exception = field(*handler, "type");
        if exception != NONE {
            text.push(' ');
            text.push_str(&render(exception, PREC_TEST)?);
        }
        if let Some(bound) = value::as_str(field(*handler, "name")) {
            text.push_str(" as ");
            text.push_str(bound);
        }
        text.push_str(":\n");
        text.push_str(&render_body(*handler)?);
    }
    let orelse = value::as_list(field(node, "orelse")).unwrap_or(&[]);
    if !orelse.is_empty() {
        text.push_str("\nelse:\n");
        text.push_str(&render_statements(orelse)?);
    }
    let finalbody = value::as_list(field(node, "finalbody")).unwrap_or(&[]);
    if !finalbody.is_empty() {
        text.push_str("\nfinally:\n");
        text.push_str(&render_statements(finalbody)?);
    }
    Ok(text)
}

/// Renders a `match` statement and its cases.
fn render_match(node: i64) -> Result<String, String> {
    let mut text = format!("match {}:\n", render(field(node, "subject"), PREC_TEST)?);
    let cases = value::as_list(field(node, "cases")).unwrap_or(&[]);
    if cases.is_empty() {
        text.push_str("    pass");
        return Ok(text);
    }
    let mut parts = Vec::with_capacity(cases.len());
    for case in cases {
        if node_name(*case) != Some("match_case") {
            return Err("ast.Match expects match_case entries".to_string());
        }
        let mut entry = format!("    case {}", render_pattern(field(*case, "pattern"))?);
        let guard = field(*case, "guard");
        if guard != NONE {
            entry.push_str(" if ");
            entry.push_str(&render(guard, PREC_TEST)?);
        }
        entry.push_str(":\n");
        entry.push_str(&indent_all(&render_body(*case)?));
        parts.push(entry);
    }
    text.push_str(&parts.join("\n"));
    Ok(text)
}

fn render_pattern(node: i64) -> Result<String, String> {
    render_pattern_prec(node, 0)
}

/// Renders a pattern, parenthesizing it when the surrounding pattern context
/// needs a tighter precedence (`MatchOr` inside `MatchOr` or `MatchAs`).
fn render_pattern_prec(node: i64, min_precedence: u8) -> Result<String, String> {
    let Some(name) = node_name(node) else {
        return Err("pattern is not an AST node".to_string());
    };
    let (text, precedence) = match name {
        "MatchValue" => (render(field(node, "value"), PREC_TEST)?, PREC_TEST),
        "MatchSingleton" => (render_constant(node), PREC_TEST),
        "MatchSequence" => {
            let mut parts = Vec::new();
            for pattern in value::as_list(field(node, "patterns")).unwrap_or(&[]) {
                parts.push(render_pattern_prec(*pattern, PREC_TEST)?);
            }
            (format!("[{}]", parts.join(", ")), PREC_TEST)
        }
        "MatchStar" => {
            let text = match value::as_str(field(node, "name")) {
                Some(name) => format!("*{name}"),
                None => "*_".to_string(),
            };
            (text, PREC_TEST)
        }
        "MatchMapping" => {
            let keys = value::as_list(field(node, "keys")).unwrap_or(&[]);
            let patterns = value::as_list(field(node, "patterns")).unwrap_or(&[]);
            let mut parts = Vec::new();
            for (key, pattern) in keys.iter().zip(patterns) {
                parts.push(format!(
                    "{}: {}",
                    render(*key, PREC_TEST)?,
                    render_pattern_prec(*pattern, PREC_TEST)?
                ));
            }
            if let Some(rest) = value::as_str(field(node, "rest")) {
                parts.push(format!("**{rest}"));
            }
            (format!("{{{}}}", parts.join(", ")), PREC_TEST)
        }
        "MatchClass" => {
            let mut text = render(field(node, "cls"), PREC_ATOM)?;
            let mut parts = Vec::new();
            for pattern in value::as_list(field(node, "patterns")).unwrap_or(&[]) {
                parts.push(render_pattern_prec(*pattern, PREC_TEST)?);
            }
            let attrs = value::as_list(field(node, "kwd_attrs")).unwrap_or(&[]);
            let patterns = value::as_list(field(node, "kwd_patterns")).unwrap_or(&[]);
            for (attr, pattern) in attrs.iter().zip(patterns) {
                let Some(attr) = value::as_str(*attr) else {
                    continue;
                };
                parts.push(format!(
                    "{attr}={}",
                    render_pattern_prec(*pattern, PREC_TEST)?
                ));
            }
            text.push('(');
            text.push_str(&parts.join(", "));
            text.push(')');
            (text, PREC_TEST)
        }
        "MatchAs" => {
            let pattern_name = value::as_str(field(node, "name"));
            let pattern = field(node, "pattern");
            if pattern_name.is_none() {
                ("_".to_string(), PREC_TEST)
            } else if pattern == NONE {
                (pattern_name.unwrap_or("_").to_string(), PREC_TEST)
            } else {
                let inner = render_pattern_prec(pattern, PREC_BOR)?;
                (
                    format!("{inner} as {}", pattern_name.unwrap_or("_")),
                    PREC_TEST,
                )
            }
        }
        "MatchOr" => {
            let mut parts = Vec::new();
            for pattern in value::as_list(field(node, "patterns")).unwrap_or(&[]) {
                parts.push(render_pattern_prec(*pattern, PREC_BOR + 1)?);
            }
            (parts.join(" | "), PREC_BOR)
        }
        other => {
            return Err(format!(
                "ast.unparse() does not support the '{other}' pattern in Hydro"
            ))
        }
    };
    // Only `MatchOr`/`MatchAs` honor the surrounding pattern precedence in
    // CPython's unparser; sequence/mapping/class patterns never add parens.
    let respects_precedence = matches!(name, "MatchOr" | "MatchAs");
    if respects_precedence && precedence < min_precedence {
        Ok(format!("({text})"))
    } else {
        Ok(text)
    }
}

/// Metadata for a `TypeIgnore` entry: the statement line it annotates and the
/// `ignore` suffix to spell after `# type:`.
fn type_ignore_entries(node: i64) -> Vec<(Option<i64>, String)> {
    let mut entries = Vec::new();
    for ignore in value::as_list(field(node, "type_ignores")).unwrap_or(&[]) {
        let lineno = value::as_integer(field(*ignore, "lineno"));
        let tag = value::as_str(field(*ignore, "tag"))
            .map(str::to_string)
            .unwrap_or_default();
        entries.push((lineno, tag));
    }
    entries
}

/// Appends `suffix` at the end of a rendered statement's first line.
fn append_to_first_line(text: String, suffix: &str) -> String {
    match text.find('\n') {
        Some(position) => format!("{}{suffix}{}", &text[..position], &text[position..]),
        None => format!("{text}{suffix}"),
    }
}

fn statement_lineno(node: i64) -> Option<i64> {
    value::as_integer(value::instance_attr(node, "lineno")?)
}

fn render_module_body(node: i64) -> Result<String, String> {
    let statements = value::as_list(field(node, "body")).unwrap_or(&[]);
    let ignores = type_ignore_entries(node);
    let mut parts = Vec::with_capacity(statements.len());
    let mut start = 0usize;
    if let Some(docstring) = docstring_node(node) {
        parts.push((render_docstring(docstring)?, false));
        start = 1;
    }
    for statement in &statements[start..] {
        let mut text = render_statement(*statement)?;
        if let Some(lineno) = statement_lineno(*statement) {
            if let Some((_, tag)) = ignores.iter().find(|(line, _)| *line == Some(lineno)) {
                text = append_to_first_line(text, &format!(" # type: ignore{tag}"));
            }
        }
        parts.push((text, definition_statement(*statement)));
    }
    Ok(join_statement_parts(&parts, false))
}

/// Renders an `Interactive` module: top-level simple statements are separated
/// by `; `, compound statements by newlines, and (unlike `Module`) a leading
/// string statement is *not* treated as a docstring.
fn render_interactive_body(node: i64) -> Result<String, String> {
    let statements = value::as_list(field(node, "body")).unwrap_or(&[]);
    let mut parts: Vec<(String, bool, bool)> = Vec::with_capacity(statements.len());
    for statement in statements {
        let text = render_statement(*statement)?;
        parts.push((
            text,
            definition_statement(*statement),
            !compound_statement(*statement),
        ));
    }
    let mut out = String::new();
    for (index, (text, blank, simple)) in parts.iter().enumerate() {
        if index > 0 {
            if *blank {
                out.push_str("\n\n");
            } else if *simple && parts[index - 1].2 {
                out.push_str("; ");
            } else {
                out.push('\n');
            }
        }
        out.push_str(text);
    }
    Ok(out)
}

/// Renders an `ast.FunctionType` (`(int, str) -> None`).
fn render_function_type(node: i64) -> Result<String, String> {
    let mut arguments = Vec::new();
    for argument in value::as_list(field(node, "argtypes")).unwrap_or(&[]) {
        arguments.push(render(*argument, PREC_TEST)?);
    }
    let returns = render(field(node, "returns"), PREC_TEST)?;
    Ok(format!("({}) -> {returns}", arguments.join(", ")))
}

/// Renders a suite: the docstring (if any) plus every statement on its own
/// line, indented four spaces.
fn render_body(node: i64) -> Result<String, String> {
    let statements = value::as_list(field(node, "body")).unwrap_or(&[]);
    if statements.is_empty() {
        return Ok("    pass".to_string());
    }
    let mut parts = Vec::with_capacity(statements.len());
    let mut start = 0usize;
    if let Some(docstring) = docstring_node(node) {
        parts.push((format!("    {}", render_docstring(docstring)?), false));
        start = 1;
    }
    for statement in &statements[start..] {
        parts.push((
            indent_all(&render_statement(*statement)?),
            definition_statement(*statement),
        ));
    }
    if parts.is_empty() {
        return Ok("    pass".to_string());
    }
    Ok(join_statement_parts(&parts, true))
}

/// The first body statement when it is a string constant: the docstring
/// CPython's unparser writes with triple quotes.
fn docstring_node(node: i64) -> Option<i64> {
    if !matches!(
        node_name(node),
        Some("Module" | "FunctionDef" | "AsyncFunctionDef" | "ClassDef")
    ) {
        return None;
    }
    let first = *value::as_list(field(node, "body"))?.first()?;
    if node_name(first) != Some("Expr") {
        return None;
    }
    let value_node = field(first, "value");
    if node_name(value_node) != Some("Constant") {
        return None;
    }
    value::as_str(field(value_node, "value"))?;
    Some(value_node)
}

/// Renders a string constant as a triple-quoted docstring.
fn render_docstring(node: i64) -> Result<String, String> {
    let Some(text) = value::as_str(field(node, "value")) else {
        return Err("docstring must be a str constant".to_string());
    };
    let mut out = String::new();
    if value::as_str(field(node, "kind")) == Some("u") {
        out.push('u');
    }
    let (escaped, quotes) = str_literal_helper(text, &QUOTE_MULTI, false);
    let quote = quotes.first().copied().unwrap_or("\"\"\"");
    out.push_str(quote);
    out.push_str(&escaped);
    out.push_str(quote);
    Ok(out)
}

/// Renders the decorators and `def`/`async def` header, then the body.
fn render_function(node: i64, is_async: bool) -> Result<String, String> {
    let mut out = String::new();
    for decorator in value::as_list(field(node, "decorator_list")).unwrap_or(&[]) {
        out.push('@');
        out.push_str(&render(*decorator, PREC_TEST)?);
        out.push('\n');
    }
    if is_async {
        out.push_str("async ");
    }
    out.push_str("def ");
    let Some(name) = value::as_str(field(node, "name")) else {
        return Err("ast.FunctionDef is missing its name".to_string());
    };
    out.push_str(name);
    out.push_str(&render_type_params(node)?);
    out.push('(');
    out.push_str(&render_arguments(field(node, "args"))?);
    out.push(')');
    let returns = field(node, "returns");
    if returns != NONE {
        out.push_str(" -> ");
        out.push_str(&render(returns, PREC_TEST)?);
    }
    out.push(':');
    out.push_str(&type_comment_suffix(node)?);
    out.push('\n');
    out.push_str(&render_body(node)?);
    Ok(out)
}

/// Renders a `class` statement header and body.
fn render_class(node: i64) -> Result<String, String> {
    let mut out = String::new();
    for decorator in value::as_list(field(node, "decorator_list")).unwrap_or(&[]) {
        out.push('@');
        out.push_str(&render(*decorator, PREC_TEST)?);
        out.push('\n');
    }
    out.push_str("class ");
    let Some(name) = value::as_str(field(node, "name")) else {
        return Err("ast.ClassDef is missing its name".to_string());
    };
    out.push_str(name);
    out.push_str(&render_type_params(node)?);
    let mut header = Vec::new();
    for base in value::as_list(field(node, "bases")).unwrap_or(&[]) {
        header.push(render(*base, PREC_TEST)?);
    }
    for keyword in value::as_list(field(node, "keywords")).unwrap_or(&[]) {
        header.push(render_keyword(*keyword)?);
    }
    if !header.is_empty() {
        out.push('(');
        out.push_str(&header.join(", "));
        out.push(')');
    }
    out.push_str(":\n");
    out.push_str(&render_body(node)?);
    Ok(out)
}

/// Renders the PEP 695 type-parameter list (`[T, *Ts, **P]`), if any.
fn render_type_params(node: i64) -> Result<String, String> {
    let mut parts = Vec::new();
    for parameter in value::as_list(field(node, "type_params")).unwrap_or(&[]) {
        let Some(kind) = node_name(*parameter) else {
            return Err("type parameter is not an AST node".to_string());
        };
        let Some(name) = value::as_str(field(*parameter, "name")) else {
            return Err("type parameter is missing its name".to_string());
        };
        let mut text = String::new();
        match kind {
            "TypeVar" => {
                text.push_str(name);
                let bound = field(*parameter, "bound");
                if bound != NONE {
                    text.push_str(": ");
                    text.push_str(&render(bound, PREC_TEST)?);
                }
            }
            "TypeVarTuple" => {
                text.push('*');
                text.push_str(name);
            }
            "ParamSpec" => {
                text.push_str("**");
                text.push_str(name);
            }
            other => return Err(format!("unknown type parameter '{other}'")),
        }
        let default = field(*parameter, "default_value");
        if default != NONE {
            text.push_str(" = ");
            text.push_str(&render(default, PREC_TEST)?);
        }
        parts.push(text);
    }
    if parts.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("[{}]", parts.join(", ")))
    }
}

/// Renders an `ast.arguments` node, defaults attached to the trailing
/// positional parameters and keyword-only arguments.
fn render_arguments(node: i64) -> Result<String, String> {
    let mut fields = Vec::new();
    let posonly = value::as_list(field(node, "posonlyargs")).unwrap_or(&[]);
    let args = value::as_list(field(node, "args")).unwrap_or(&[]);
    let kwonly = value::as_list(field(node, "kwonlyargs")).unwrap_or(&[]);
    let kw_defaults = value::as_list(field(node, "kw_defaults")).unwrap_or(&[]);
    let defaults = value::as_list(field(node, "defaults")).unwrap_or(&[]);
    let positional: Vec<i64> = posonly.iter().chain(args.iter()).copied().collect();
    let default_start = positional.len().saturating_sub(defaults.len());
    for (index, argument) in positional.iter().enumerate() {
        let mut text = render_arg(*argument)?;
        if index >= default_start {
            if let Some(default) = defaults.get(index - default_start) {
                text.push('=');
                text.push_str(&render(*default, PREC_TEST)?);
            }
        }
        fields.push(text);
        if !posonly.is_empty() && index + 1 == posonly.len() {
            fields.push("/".to_string());
        }
    }
    let vararg = field(node, "vararg");
    if vararg != NONE {
        fields.push(format!("*{}", render_arg(vararg)?));
    } else if !kwonly.is_empty() {
        fields.push("*".to_string());
    }
    for (index, argument) in kwonly.iter().enumerate() {
        let mut text = render_arg(*argument)?;
        if let Some(default) = kw_defaults.get(index) {
            if *default != NONE {
                text.push('=');
                text.push_str(&render(*default, PREC_TEST)?);
            }
        }
        fields.push(text);
    }
    let kwarg = field(node, "kwarg");
    if kwarg != NONE {
        fields.push(format!("**{}", render_arg(kwarg)?));
    }
    Ok(fields.join(", "))
}

/// Renders one `ast.arg`: the name plus its optional annotation.
fn render_arg(node: i64) -> Result<String, String> {
    let Some(name) = value::as_str(field(node, "arg")) else {
        return Err("ast.arg is missing its arg".to_string());
    };
    let mut text = name.to_string();
    let annotation = field(node, "annotation");
    if annotation != NONE {
        text.push_str(": ");
        text.push_str(&render(annotation, PREC_TEST)?);
    }
    Ok(text)
}

/// Doubles literal braces so the text round-trips through an f/t-string.
fn escape_braces(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '{' => out.push_str("{{"),
            '}' => out.push_str("}}"),
            other => out.push(other),
        }
    }
}

/// CPython's `c.isprintable()` approximation (unicode categories `Cc`, `Cf`,
/// `Cs`, `Co`, `Cn`, `Zl`, `Zp` and separators other than the space).
fn python_printable(ch: char) -> bool {
    if value::is_surrogate_code(value::storage_char_to_code(ch)) {
        return false;
    }
    if ch.is_control() {
        return false;
    }
    !matches!(
        ch,
        '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
            | '\u{205f}' | '\u{3000}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{ad}' | '\u{61c}' | '\u{180e}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e000}'..='\u{f8ff}'
    )
}

/// One character rendered the way `str.encode("unicode_escape")` does.
fn unicode_escape_char(ch: char) -> String {
    match ch {
        '\\' => "\\\\".to_string(),
        '\n' => "\\n".to_string(),
        '\r' => "\\r".to_string(),
        '\t' => "\\t".to_string(),
        _ => {
            let code = value::storage_char_to_code(ch);
            if code <= 0xff {
                format!("\\x{code:02x}")
            } else if code <= 0xffff {
                format!("\\u{code:04x}")
            } else {
                format!("\\U{code:08x}")
            }
        }
    }
}

/// CPython's `_str_literal_helper`: escape `string` and report which quote
/// spellings can be used around it.
fn str_literal_helper(
    string: &str,
    quote_types: &[&'static str],
    escape_special_whitespace: bool,
) -> (String, Vec<&'static str>) {
    let mut escaped = String::new();
    for ch in string.chars() {
        if !escape_special_whitespace && (ch == '\n' || ch == '\t') {
            escaped.push(ch);
        } else if ch == '\\' || !python_printable(ch) {
            escaped.push_str(&unicode_escape_char(ch));
        } else {
            escaped.push(ch);
        }
    }
    let mut possible: Vec<&'static str> = quote_types.to_vec();
    if escaped.contains('\n') {
        possible.retain(|quote| QUOTE_MULTI.contains(quote));
    }
    possible.retain(|quote| !escaped.contains(*quote));
    if possible.is_empty() {
        // Fallback to `repr` on the original string, preferring one of the
        // allowed quote types so docstrings keep triple quotes.
        let repr_text = value::quote_str(string);
        let first = repr_text.chars().next().unwrap_or('\'');
        let quote = quote_types
            .iter()
            .copied()
            .find(|quote| quote.contains(first))
            .unwrap_or(if first == '"' { "\"" } else { "'" });
        let inner = if repr_text.len() >= 2 {
            repr_text[1..repr_text.len() - 1].to_string()
        } else {
            String::new()
        };
        return (inner, vec![quote]);
    }
    if !escaped.is_empty() {
        let last = escaped.chars().next_back();
        possible.sort_by_key(|quote| quote.chars().next() == last);
        if possible[0].chars().next() == last {
            let mut chars: Vec<char> = escaped.chars().collect();
            chars.pop();
            let mut text: String = chars.into_iter().collect();
            if let Some(last) = last {
                text.push('\\');
                text.push(last);
            }
            escaped = text;
        }
    }
    (escaped, possible)
}

/// Renders `ast.JoinedStr` (`prefix` `"f"`) or `ast.TemplateStr` (`"t"`) as a
/// single string literal, following CPython's quote-selection algorithm.
fn write_format_string(node: i64, prefix: &str) -> Result<(String, u8), String> {
    let values = value::as_list(field(node, "values")).unwrap_or(&[]);
    let mut parts: Vec<(String, bool)> = Vec::with_capacity(values.len());
    for item in values {
        match node_name(*item) {
            Some("Constant") => match value::as_str(field(*item, "value")) {
                Some(text) => {
                    let mut body = String::new();
                    escape_braces(&mut body, text);
                    parts.push((body, true));
                }
                None => {
                    return Err(
                        "ast f-string constants must be str; non-str constants are not \
                         representable"
                            .to_string(),
                    )
                }
            },
            Some("FormattedValue") => {
                parts.push((render_interpolation_text(*item, false)?, false))
            }
            Some("Interpolation") => parts.push((render_interpolation_text(*item, true)?, false)),
            Some(other) => {
                return Err(format!(
                    "ast.unparse() cannot render the '{other}' node inside a formatted string"
                ))
            }
            None => return Err("ast formatted string has a non-AST value".to_string()),
        }
    }
    let mut quote_types: Vec<&'static str> = QUOTE_ALL.to_vec();
    let mut rendered: Vec<String> = Vec::with_capacity(parts.len());
    let mut fallback = false;
    for (text, is_constant) in &parts {
        if *is_constant {
            let (escaped, new_quotes) = str_literal_helper(text, &quote_types, true);
            if new_quotes.iter().all(|quote| !quote_types.contains(quote)) {
                fallback = true;
                break;
            }
            quote_types = new_quotes;
            rendered.push(escaped);
        } else {
            let mut allowed = quote_types.clone();
            if text.contains('\n') {
                allowed.retain(|quote| QUOTE_MULTI.contains(quote));
            }
            let filtered: Vec<&'static str> = allowed
                .iter()
                .copied()
                .filter(|quote| !text.contains(*quote))
                .collect();
            if !filtered.is_empty() {
                quote_types = filtered;
            }
            rendered.push(text.clone());
        }
    }
    if fallback {
        quote_types = vec!["'''"];
        rendered.clear();
        for (text, is_constant) in &parts {
            if *is_constant {
                // CPython prefixes only a double quote, then relies on
                // `repr` starting with `'"` so it can strip that prefix.
                let quoted = format!("\"{text}");
                let repr_text = value::quote_str(&quoted);
                let stripped = if repr_text.len() >= 3 {
                    repr_text[2..repr_text.len() - 1].to_string()
                } else {
                    String::new()
                };
                rendered.push(stripped);
            } else {
                rendered.push(text.clone());
            }
        }
    }
    let quote = quote_types.first().copied().unwrap_or("'");
    Ok((
        format!("{prefix}{quote}{}{quote}", rendered.concat()),
        PREC_ATOM,
    ))
}

/// One `{expression!conversion:format_spec}` replacement field.
///
/// An `Interpolation` carrying source text in `str` uses it verbatim (the
/// shape `annotationlib` builds). When `str` is absent/`None` — every
/// `FormattedValue`, and an `Interpolation` built from `value` alone — the
/// `value` node is rendered instead, exactly like CPython's unparser.
fn render_interpolation_text(node: i64, use_str_attr: bool) -> Result<String, String> {
    let expression = if use_str_attr {
        match value::as_str(field(node, "str")) {
            Some(text) => text.to_string(),
            None => render(field(node, "value"), PREC_OR)?,
        }
    } else {
        render(field(node, "value"), PREC_OR)?
    };
    let mut out = String::from("{");
    if expression.starts_with('{') {
        // Separate the pairs of opening brackets as `{ {`.
        out.push(' ');
    }
    out.push_str(&expression);
    let conversion = value::as_integer(field(node, "conversion")).unwrap_or(-1);
    if conversion != -1 {
        out.push('!');
        // CPython spells the conversion as the ordinal of the flag character.
        out.push(
            u32::try_from(conversion)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or('\u{fffd}'),
        );
    }
    let format_spec = field(node, "format_spec");
    if format_spec != NONE {
        out.push(':');
        render_ftstring_inner(format_spec, true, &mut out)?;
    }
    out.push('}');
    Ok(out)
}

/// CPython's `_write_ftstring_inner`: literal fragments double their braces
/// (format-spec fragments also escape backslashes, quotes and newlines).
fn render_ftstring_inner(
    node: i64,
    is_format_spec: bool,
    out: &mut String,
) -> Result<(), String> {
    match node_name(node) {
        Some("JoinedStr") => {
            for item in value::as_list(field(node, "values")).unwrap_or(&[]) {
                render_ftstring_inner(*item, is_format_spec, out)?;
            }
            Ok(())
        }
        Some("Constant") => {
            let Some(text) = value::as_str(field(node, "value")) else {
                return Err("formatted string constants must be str".to_string());
            };
            let mut value = text.replace('{', "{{").replace('}', "}}");
            if is_format_spec {
                value = value
                    .replace('\\', "\\\\")
                    .replace('\'', "\\'")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n");
            }
            out.push_str(&value);
            Ok(())
        }
        Some("FormattedValue") => {
            out.push_str(&render_interpolation_text(node, false)?);
            Ok(())
        }
        Some("Interpolation") => {
            out.push_str(&render_interpolation_text(node, true)?);
            Ok(())
        }
        Some(other) => Err(format!(
            "ast.unparse() cannot render the '{other}' node inside a formatted string"
        )),
        None => Err("ast formatted string has a non-AST value".to_string()),
    }
}

fn render_slice(node: i64) -> Result<String, String> {
    let mut text = String::new();
    let lower = field(node, "lower");
    if lower != NONE {
        text.push_str(&render(lower, PREC_TEST)?);
    }
    text.push(':');
    let upper = field(node, "upper");
    if upper != NONE {
        text.push_str(&render(upper, PREC_TEST)?);
    }
    let step = field(node, "step");
    if step != NONE {
        text.push(':');
        text.push_str(&render(step, PREC_TEST)?);
    }
    Ok(text)
}

fn render_keyword(node: i64) -> Result<String, String> {
    let value_text = render(field(node, "value"), PREC_TEST)?;
    let argument = field(node, "arg");
    if argument == NONE {
        Ok(format!("**{value_text}"))
    } else {
        let Some(name) = value::as_str(argument) else {
            return Err("ast.keyword has an invalid arg".to_string());
        };
        Ok(format!("{name}={value_text}"))
    }
}

/// Renders a tuple's elements without the surrounding parentheses, with the
/// trailing comma CPython adds to a one-element tuple.
fn render_tuple_items(items: &[i64]) -> Result<String, String> {
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        parts.push(render(*item, PREC_TEST)?);
    }
    if parts.len() == 1 {
        Ok(format!("{},", parts[0]))
    } else {
        Ok(parts.join(", "))
    }
}

fn render_sequence_body(name: &str, items: &[i64]) -> Result<String, String> {
    match name {
        "Tuple" => render_tuple_items(items),
        "List" => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(render(*item, PREC_TEST)?);
            }
            Ok(format!("[{}]", parts.join(", ")))
        }
        "Set" => {
            if items.is_empty() {
                // `{}` would be an empty dict, and `set` might be shadowed.
                return Ok("{*()}".to_string());
            }
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(render(*item, PREC_TEST)?);
            }
            Ok(format!("{{{}}}", parts.join(", ")))
        }
        _ => Err(format!("unknown sequence node '{name}'")),
    }
}

fn render_sequence(name: &str, node: i64) -> Result<(String, u8), String> {
    let items = value::as_list(field(node, "elts")).unwrap_or(&[]);
    if name == "Tuple" {
        if items.is_empty() {
            return Ok(("()".to_string(), PREC_ATOM));
        }
        // Parentheses are added by `render` when the tuple sits where its
        // precedence requires them (assignment targets and subscripts omit
        // them).
        return Ok((render_tuple_items(items)?, PREC_TUPLE));
    }
    Ok((render_sequence_body(name, items)?, PREC_ATOM))
}

/// Renders the `for`/`if` clauses shared by every comprehension node.
fn render_comprehensions(node: i64) -> Result<String, String> {
    let mut out = String::new();
    for generator in value::as_list(field(node, "generators")).unwrap_or(&[]) {
        if node_name(*generator) != Some("comprehension") {
            return Err("ast comprehension expected a comprehension node".to_string());
        }
        if field(*generator, "is_async") == TRUE {
            out.push_str(" async for ");
        } else {
            out.push_str(" for ");
        }
        out.push_str(&render(field(*generator, "target"), PREC_TUPLE)?);
        out.push_str(" in ");
        out.push_str(&render(field(*generator, "iter"), PREC_OR)?);
        for condition in value::as_list(field(*generator, "ifs")).unwrap_or(&[]) {
            out.push_str(" if ");
            out.push_str(&render(*condition, PREC_OR)?);
        }
    }
    Ok(out)
}

fn render_comprehension_node(node: i64) -> Result<(String, u8), String> {
    let Some(name) = node_name(node) else {
        return Err("comprehension is not an AST node".to_string());
    };
    let (open, close) = match name {
        "ListComp" => ("[", "]"),
        "SetComp" => ("{", "}"),
        "GeneratorExp" => ("(", ")"),
        other => return Err(format!("unknown comprehension node '{other}'")),
    };
    let elt = render(field(node, "elt"), PREC_TEST)?;
    let generators = render_comprehensions(node)?;
    Ok((format!("{open}{elt}{generators}{close}"), PREC_ATOM))
}

fn render_dict_comprehension(node: i64) -> Result<(String, u8), String> {
    let key = render(field(node, "key"), PREC_TEST)?;
    let value_text = render(field(node, "value"), PREC_TEST)?;
    let generators = render_comprehensions(node)?;
    Ok((
        format!("{{{key}: {value_text}{generators}}}"),
        PREC_ATOM,
    ))
}

fn render_dict(node: i64) -> Result<(String, u8), String> {
    let keys = value::as_list(field(node, "keys")).unwrap_or(&[]);
    let values = value::as_list(field(node, "values")).unwrap_or(&[]);
    if keys.len() != values.len() {
        return Err("ast.Dict has mismatched keys/values".to_string());
    }
    let mut parts = Vec::with_capacity(keys.len());
    for (key, value) in keys.iter().zip(values) {
        if *key == NONE {
            parts.push(format!("**{}", render(*value, PREC_BOR)?));
        } else {
            parts.push(format!(
                "{}: {}",
                render(*key, PREC_TEST)?,
                render(*value, PREC_TEST)?
            ));
        }
    }
    Ok((format!("{{{}}}", parts.join(", ")), PREC_ATOM))
}

fn operator_symbol(node: i64) -> Result<(&'static str, u8), String> {
    let Some(name) = node_name(node) else {
        return Err("operator is not an AST node".to_string());
    };
    Ok(match name {
        "Add" => ("+", PREC_SUM),
        "Sub" => ("-", PREC_SUM),
        "Mult" => ("*", PREC_TERM),
        "MatMult" => ("@", PREC_TERM),
        "Div" => ("/", PREC_TERM),
        "FloorDiv" => ("//", PREC_TERM),
        "Mod" => ("%", PREC_TERM),
        "Pow" => ("**", PREC_POWER),
        "LShift" => ("<<", PREC_SHIFT),
        "RShift" => (">>", PREC_SHIFT),
        "BitOr" => ("|", PREC_BOR),
        "BitXor" => ("^", PREC_BXOR),
        "BitAnd" => ("&", PREC_BAND),
        other => return Err(format!("unknown binary operator '{other}'")),
    })
}

fn render_binop(node: i64) -> Result<(String, u8), String> {
    let op = field(node, "op");
    let (symbol, precedence) = operator_symbol(op)?;
    let (left_min, right_min) = if symbol == "**" {
        (PREC_AWAIT, PREC_POWER)
    } else {
        (precedence, precedence + 1)
    };
    let left = render(field(node, "left"), left_min)?;
    let right = render(field(node, "right"), right_min)?;
    Ok((format!("{left} {symbol} {right}"), precedence))
}

fn render_unary(node: i64) -> Result<(String, u8), String> {
    let op = field(node, "op");
    let Some(name) = node_name(op) else {
        return Err("unary operator is not an AST node".to_string());
    };
    let operand = render(field(node, "operand"), PREC_FACTOR)?;
    match name {
        "UAdd" => Ok((format!("+{operand}"), PREC_FACTOR)),
        "USub" => Ok((format!("-{operand}"), PREC_FACTOR)),
        "Invert" => Ok((format!("~{operand}"), PREC_FACTOR)),
        "Not" => {
            let operand = render(field(node, "operand"), PREC_NOT)?;
            Ok((format!("not {operand}"), PREC_NOT))
        }
        other => Err(format!("unknown unary operator '{other}'")),
    }
}

fn render_boolop(node: i64) -> Result<(String, u8), String> {
    let op = field(node, "op");
    let Some(name) = node_name(op) else {
        return Err("boolean operator is not an AST node".to_string());
    };
    let (word, precedence) = match name {
        "And" => ("and", PREC_AND),
        "Or" => ("or", PREC_OR),
        other => return Err(format!("unknown boolean operator '{other}'")),
    };
    let mut parts = Vec::new();
    for (index, value) in value::as_list(field(node, "values"))
        .unwrap_or(&[])
        .iter()
        .enumerate()
    {
        // CPython assigns each operand a successively tighter precedence so a
        // nested same-operator `BoolOp` keeps its parentheses.
        let min = precedence
            .saturating_add(1)
            .saturating_add(u8::try_from(index).unwrap_or(u8::MAX))
            .min(PREC_ATOM);
        parts.push(render(*value, min)?);
    }
    if parts.len() < 2 {
        return Err("ast.BoolOp needs at least two values".to_string());
    }
    Ok((parts.join(&format!(" {word} ")), precedence))
}

fn render_compare(node: i64) -> Result<(String, u8), String> {
    let mut text = render(field(node, "left"), PREC_BOR)?;
    let ops = value::as_list(field(node, "ops")).unwrap_or(&[]);
    let comparators = value::as_list(field(node, "comparators")).unwrap_or(&[]);
    if ops.len() != comparators.len() {
        return Err("ast.Compare has mismatched ops/comparators".to_string());
    }
    for (op, comparator) in ops.iter().zip(comparators) {
        let Some(name) = node_name(*op) else {
            return Err("comparison operator is not an AST node".to_string());
        };
        let symbol = match name {
            "Eq" => "==",
            "NotEq" => "!=",
            "Lt" => "<",
            "LtE" => "<=",
            "Gt" => ">",
            "GtE" => ">=",
            "Is" => "is",
            "IsNot" => "is not",
            "In" => "in",
            "NotIn" => "not in",
            other => return Err(format!("unknown comparison operator '{other}'")),
        };
        text.push_str(&format!(" {symbol} {}", render(*comparator, PREC_BOR)?));
    }
    Ok((text, PREC_CMP))
}

/// `ast.fix_missing_locations(node)`: fills absent source positions.
fn fix_missing_locations(args: &[i64]) -> i64 {
    let Some(node) = args.first().copied() else {
        return type_error("fix_missing_locations() missing required argument 'node'");
    };
    fill_locations(node);
    node
}

fn fill_locations(node: i64) {
    if !is_ast_instance(node) {
        return;
    }
    let Some(name) = node_name(node) else {
        return;
    };
    for (field_name, default) in [
        ("lineno", 1),
        ("col_offset", 0),
        ("end_lineno", 1),
        ("end_col_offset", 0),
    ] {
        let current = value::instance_attr(node, field_name);
        if matches!(current, None | Some(NONE)) {
            value::instance_setattr(node, field_name.to_string(), ops::int_result(default));
        }
    }
    let Some(spec) = NODE_SPECS.iter().find(|spec| spec.name == name) else {
        return;
    };
    for field_name in spec.fields {
        let child = field(node, *field_name);
        if child == NONE {
            continue;
        }
        if is_ast_instance(child) {
            fill_locations(child);
        } else if let Some(items) = value::as_list(child) {
            for item in items {
                fill_locations(*item);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// NodeVisitor / NodeTransformer
// ---------------------------------------------------------------------------

fn visit_node(visitor: i64, node: i64) -> i64 {
    if !is_ast_instance(node) {
        return node;
    }
    let Some(name) = node_name(node) else {
        return node;
    };
    let method = format!("visit_{name}");
    if let Some(class) = value::instance_class_value(visitor) {
        if value::class_method(class, &method).is_some() {
            return methods::call(visitor, method.as_ptr(), method.len(), 1, &node);
        }
    }
    generic_visit(visitor, node)
}

fn generic_visit(visitor: i64, node: i64) -> i64 {
    let Some(name) = node_name(node) else {
        return node;
    };
    let Some(spec) = NODE_SPECS.iter().find(|spec| spec.name == name) else {
        return node;
    };
    for field_name in spec.fields {
        let child = field(node, *field_name);
        if child == NONE {
            continue;
        }
        if is_ast_instance(child) {
            let replacement = visit_node(visitor, child);
            if replacement != child && replacement != NONE {
                value::instance_setattr(node, (*field_name).to_string(), replacement);
            }
        } else if let Some(items) = value::as_list(child) {
            let length = items.len();
            for index in 0..length {
                let item = items[index];
                if !is_ast_instance(item) {
                    continue;
                }
                let replacement = visit_node(visitor, item);
                if replacement != item && replacement != NONE {
                    if let Some(mut items) = value::list_items_mut(child) {
                        items[index] = replacement;
                    }
                    heap::write_barrier_edge(child, replacement);
                }
            }
        }
    }
    node
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

/// `walk(node)`: every AST node in the tree, breadth-first from `node`.
///
/// Matches CPython's `deque`-based `ast.walk`: the root is yielded first and
/// each node's children (field order, list elements in order) follow. Nodes
/// reachable from the input are rooted while the result list grows.
fn walk(args: &[i64]) -> i64 {
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    let mut queue: Vec<i64> = vec![args.first().copied().unwrap_or(NONE)];
    let mut cursor = 0usize;
    while cursor < queue.len() {
        let node = queue[cursor];
        cursor += 1;
        if !is_ast_instance(node) {
            continue;
        }
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(node);
            heap::write_barrier_edge(result, node);
        }
        let Some(name) = node_name(node) else {
            continue;
        };
        let Some(spec) = NODE_SPECS.iter().find(|spec| spec.name == name) else {
            continue;
        };
        for field_name in spec.fields {
            let child = field(node, *field_name);
            if child == NONE {
                continue;
            }
            if is_ast_instance(child) {
                queue.push(child);
            } else if let Some(items) = value::as_list(child) {
                for item in items {
                    if is_ast_instance(*item) {
                        queue.push(*item);
                    }
                }
            }
        }
    }
    heap::release_roots(roots);
    result
}

/// `copy_location(new_node, old_node)`: copies the four position attributes
/// (`lineno`, `col_offset`, `end_lineno`, `end_col_offset`) when present.
fn copy_location(args: &[i64]) -> i64 {
    let (Some(&new_node), Some(&old_node)) = (args.first(), args.get(1)) else {
        return type_error("copy_location() requires two nodes");
    };
    if !is_ast_instance(new_node) || !is_ast_instance(old_node) {
        return type_error("copy_location() arguments must be AST nodes");
    }
    for name in ["lineno", "col_offset", "end_lineno", "end_col_offset"] {
        let current = field(old_node, name);
        if current != NONE {
            value::instance_setattr(new_node, name.to_string(), current);
        }
    }
    new_node
}

/// `ast.PyCF_*` compiler flags, from `Include/cpython/compile.h`.
pub(crate) fn constant(name: &str) -> i64 {
    let raw: i64 = match name {
        "PyCF_SOURCE_IS_UTF8" => 0x0100,
        "PyCF_DONT_IMPLY_DEDENT" => 0x0200,
        "PyCF_ONLY_AST" => 0x0400,
        "PyCF_IGNORE_COOKIE" => 0x0800,
        "PyCF_TYPE_COMMENTS" => 0x1000,
        "PyCF_ALLOW_TOP_LEVEL_AWAIT" => 0x2000,
        // `PyCF_OPTIMIZED_AST` is `PyCF_ONLY_AST | 0x8000`.
        "PyCF_OPTIMIZED_AST" => 0x8400,
        _ => {
            return exc::raise_with_message(
                exc::ATTRIBUTE_ERROR,
                &format!("module 'ast' has no attribute '{name}'"),
            )
        }
    };
    value::encode_int(raw).unwrap_or(NONE)
}

/// `ast.literal_eval(text)`: evaluates a Python literal.
fn literal_eval(value_arg: i64) -> i64 {
    let Some(source) = value::as_str(value_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "literal_eval() argument must be str, not {}",
                value::type_name(value_arg)
            ),
        );
    };
    // Copy before parsing: the parser allocates (strings, containers), and a
    // borrow into the source object would then span those allocations.
    let source = source.to_string();
    let mut parser = LiteralParser::new(&source);
    match parser.parse_document() {
        Ok(value) => value,
        Err(message) => {
            // `dict_set` reports an unhashable key itself; keep that pending
            // exception instead of replacing it with a generic parse error.
            if exc::pending() {
                return NONE;
            }
            exc::raise_with_message(VALUE_ERROR, &format!("malformed node or string: {message}"))
        }
    }
}

/// Recursive-descent parser over the characters of one literal expression.
struct LiteralParser {
    chars: Vec<char>,
    position: usize,
}

impl LiteralParser {
    fn new(source: &str) -> LiteralParser {
        LiteralParser {
            chars: source.chars().collect(),
            position: 0,
        }
    }

    /// Parses one value and rejects trailing non-whitespace input.
    fn parse_document(&mut self) -> Result<i64, String> {
        let parsed = self.parse_value(0)?;
        self.skip_whitespace();
        if self.position != self.chars.len() {
            return Err("unexpected trailing characters".to_string());
        }
        Ok(parsed)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.position += 1;
        Some(ch)
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.position += 1;
        }
    }

    /// Consumes `expected` after optional whitespace, reporting a parse error
    /// when it is absent.
    fn expect(&mut self, expected: char) -> Result<(), String> {
        self.skip_whitespace();
        if self.advance() == Some(expected) {
            Ok(())
        } else {
            Err(format!("expected '{expected}'"))
        }
    }

    /// Consumes `expected` when present (after optional whitespace).
    fn eat(&mut self, expected: char) -> bool {
        self.skip_whitespace();
        if self.peek() == Some(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<i64, String> {
        if depth > MAX_LITERAL_DEPTH {
            return Err("literal is nested too deeply".to_string());
        }
        self.skip_whitespace();
        match self.peek() {
            None => Err("unexpected end of input".to_string()),
            Some('[') => self.parse_list(depth),
            Some('(') => self.parse_tuple(depth),
            Some('{') => self.parse_dict(depth),
            Some('"' | '\'') => self.parse_string().map(value::str_alloc),
            Some('+' | '-') => self.parse_signed_value(depth),
            Some(ch) if ch.is_ascii_digit() || ch == '.' => self.parse_number(),
            Some(ch) if ch.is_alphabetic() || ch == '_' => self.parse_name(),
            Some(other) => Err(format!("unexpected character '{other}'")),
        }
    }

    /// Unary `+`/`-`: only numeric literals may carry a sign in
    /// `literal_eval`.
    fn parse_signed_value(&mut self, depth: usize) -> Result<i64, String> {
        let negative = self.advance() == Some('-');
        self.skip_whitespace();
        let parsed = self.parse_value(depth + 1)?;
        if let Some(integer) = value::as_integer(parsed) {
            let signed = if negative {
                integer.checked_neg().ok_or("integer literal too large")?
            } else {
                integer
            };
            return Ok(ops::int_result(signed));
        }
        if let Some(float) = value::as_float(parsed) {
            return Ok(value::float_new(if negative { -float } else { float }));
        }
        Err("a sign must precede a number".to_string())
    }

    fn parse_name(&mut self) -> Result<i64, String> {
        let start = self.position;
        while self
            .peek()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
        {
            self.position += 1;
        }
        let name: String = self.chars[start..self.position].iter().collect();
        match name.as_str() {
            "True" => Ok(TRUE),
            "False" => Ok(FALSE),
            "None" => Ok(NONE),
            _ => Err(format!("unknown name '{name}'")),
        }
    }

    fn parse_number(&mut self) -> Result<i64, String> {
        let start = self.position;
        let mut previous = '\0';
        while let Some(ch) = self.peek() {
            let numeric = ch.is_ascii_digit() || ch == '.';
            let exponent_marker = matches!(ch, 'e' | 'E');
            let exponent_sign = matches!(ch, '+' | '-') && matches!(previous, 'e' | 'E');
            if !(numeric || exponent_marker || exponent_sign) {
                break;
            }
            previous = ch;
            self.position += 1;
        }
        if start == self.position {
            return Err("expected a number".to_string());
        }
        let text: String = self.chars[start..self.position].iter().collect();
        if text.contains('.') || text.contains('e') || text.contains('E') {
            let parsed: f64 = text
                .parse()
                .map_err(|_| format!("invalid float '{text}'"))?;
            return Ok(value::float_new(parsed));
        }
        let parsed: i64 = text
            .parse()
            .map_err(|_| format!("invalid integer '{text}'"))?;
        Ok(ops::int_result(parsed))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let quote = self.advance().ok_or("unterminated string")?;
        let mut out = String::new();
        loop {
            let ch = self.advance().ok_or("unterminated string")?;
            if ch == quote {
                return Ok(out);
            }
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            let escape = self.advance().ok_or("unterminated escape")?;
            match escape {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                'x' => out.push(self.parse_hex_escape(2)?),
                'u' => out.push(self.parse_hex_escape(4)?),
                // Python preserves unknown escapes verbatim.
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        }
    }

    /// Reads `digits` hexadecimal digits and returns the scalar they encode.
    fn parse_hex_escape(&mut self, digits: usize) -> Result<char, String> {
        let mut code = 0u32;
        for _ in 0..digits {
            let ch = self.advance().ok_or("truncated escape")?;
            let digit = ch.to_digit(16).ok_or("invalid hexadecimal escape")?;
            code = code * 16 + digit;
        }
        value::code_to_storage_char(code).ok_or_else(|| "invalid Unicode escape".to_string())
    }

    fn parse_list(&mut self, depth: usize) -> Result<i64, String> {
        self.expect('[')?;
        let result = value::list_new(Vec::new());
        if self.eat(']') {
            return Ok(result);
        }
        loop {
            let item = self.parse_value(depth + 1)?;
            push_item(result, item);
            if self.eat(',') {
                if self.eat(']') {
                    return Ok(result);
                }
                continue;
            }
            self.expect(']')?;
            return Ok(result);
        }
    }

    fn parse_tuple(&mut self, depth: usize) -> Result<i64, String> {
        self.expect('(')?;
        if self.eat(')') {
            return Ok(value::tuple_new(Vec::new()));
        }
        // Elements are accumulated in a rooted list; `(value)` without a
        // trailing comma is plain grouping.
        let result = value::list_new(Vec::new());
        let mut had_comma = false;
        loop {
            let item = self.parse_value(depth + 1)?;
            push_item(result, item);
            if self.eat(',') {
                had_comma = true;
                if self.eat(')') {
                    break;
                }
                continue;
            }
            self.expect(')')?;
            break;
        }
        let items = value::as_list(result)
            .map(|items| items.to_vec())
            .unwrap_or_default();
        if items.len() == 1 && !had_comma {
            return Ok(items[0]);
        }
        Ok(value::tuple_new(items))
    }

    fn parse_dict(&mut self, depth: usize) -> Result<i64, String> {
        self.expect('{')?;
        let result = value::dict_new(Vec::new());
        if self.eat('}') {
            return Ok(result);
        }
        loop {
            let key = self.parse_value(depth + 1)?;
            self.expect(':')?;
            let item = self.parse_value(depth + 1)?;
            container::dict_set(result, key, item);
            if exc::pending() {
                return Err("unhashable dict key".to_string());
            }
            if self.eat(',') {
                if self.eat('}') {
                    return Ok(result);
                }
                continue;
            }
            self.expect('}')?;
            return Ok(result);
        }
    }
}

/// Appends `item` to `list`, recording the GC edge.
fn push_item(list: i64, item: i64) {
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(item);
        crate::heap::write_barrier_edge(list, item);
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    getattr: Some(attribute),
    ..ModuleDef::EMPTY
};

/// Materialises the `ast` attributes the central spec cannot express: the
/// `PyCF_*` compiler flags and the native node/operator class values.
/// Returns `None` for every other name so the central spec resolves it.
fn attribute(name: &str) -> Option<i64> {
    match name {
        "PyCF_ONLY_AST"
        | "PyCF_ALLOW_TOP_LEVEL_AWAIT"
        | "PyCF_TYPE_COMMENTS"
        | "PyCF_OPTIMIZED_AST"
        | "PyCF_SOURCE_IS_UTF8" => Some(constant(name)),
        _ => class_value("ast", name),
    }
}

#[cfg(test)]
mod tests;

