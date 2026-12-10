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

use super::ModuleDef;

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
    let ast_class = value::class_new("AST".to_string(), NONE, Vec::new());
    heap::add_thread_root(ast_class);
    let mut bases = HashMap::new();
    bases.insert("AST", ast_class);
    for name in BASE_CLASSES.iter().copied().filter(|name| *name != "AST") {
        let class = value::class_new(name.to_string(), ast_class, Vec::new());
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
        let class = value::class_new_full(
            spec.name.to_string(),
            base,
            vec![("__init__".to_string(), init, hydro_ir::MethodKind::Normal)],
            vec![("_fields".to_string(), fields_tuple)],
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
    for (name, base) in OPERATOR_CLASSES {
        let base = *bases.get(*base).unwrap_or(&ast_class);
        let class = value::class_new((*name).to_string(), base, Vec::new());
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
    Some(value::instance_new(class))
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
    let Some(source) = source.and_then(value::as_str) else {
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
    let collect_type_comments = type_comments != NONE && value::truthy(type_comments);
    if feature_version != NONE && !valid_feature_version(feature_version) {
        return type_error("parse() argument 'feature_version' must be an int or a version tuple");
    }
    let version = feature_minor(feature_version);
    let source = source.to_string();
    match mode.as_str() {
        "eval" => parse_expression_source(&source, &filename, version),
        "exec" | "single" => {
            parse_module_source(&source, &filename, collect_type_comments, version)
        }
        "func_type" => parse_func_type_source(&source, &filename),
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
        Ok(value) => value,
        Err(message) => return syntax_error(filename, &message),
    };
    let node = build_node("Expression", &[expression], &[]);
    let source = value::str_alloc(source.trim().to_string());
    let roots = heap::root_values(&[node, source]);
    value::instance_setattr(node, "_source".to_string(), source);
    heap::release_roots(roots);
    node
}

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
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                &format!(
                    "ast.parse() does not support the '{keyword}' statement in Hydro's runtime AST surface"
                ),
            )
        }
    };
    let body = value::list_new(body);
    let type_ignores = value::list_new(type_ignores);
    let node = build_node("Module", &[body, type_ignores], &[]);
    let source_value = value::str_alloc(source.to_string());
    let roots = heap::root_values(&[node, source_value]);
    value::instance_setattr(node, "_source".to_string(), source_value);
    heap::release_roots(roots);
    node
}

fn parse_func_type_source(source: &str, filename: &str) -> i64 {
    match parse_func_type(source) {
        Ok(node) => node,
        Err(message) => syntax_error(filename, &message),
    }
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
                posonlyargs.extend(args.drain(..));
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
    version: u16,
}

impl ExprParser {
    fn new_with_version(source: &str, version: u16) -> ExprParser {
        ExprParser {
            chars: source.chars().collect(),
            position: 0,
            depth: 0,
            version,
        }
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
        let result = self.parse_or();
        self.leave();
        result
    }

    fn parse_or(&mut self) -> Result<i64, String> {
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
        Ok(build_node("BoolOp", &[op, values], &[]))
    }

    fn parse_and(&mut self) -> Result<i64, String> {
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
        Ok(build_node("BoolOp", &[op, values], &[]))
    }

    fn parse_not(&mut self) -> Result<i64, String> {
        if self.eat_word("not") {
            let operand = self.parse_not()?;
            let op = operator_instance("Not").ok_or_else(|| "missing ast.Not class".to_string())?;
            return Ok(build_node("UnaryOp", &[op, operand], &[]));
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<i64, String> {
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
        Ok(build_node("Compare", &[left, ops, comparators], &[]))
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
        self.skip_ws();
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
            return Ok(build_node("UnaryOp", &[op, operand], &[]));
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Result<i64, String> {
        let base = self.parse_primary()?;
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
        Ok(build_node("BinOp", &[left, op, right], &[]))
    }

    fn parse_primary(&mut self) -> Result<i64, String> {
        self.skip_ws();
        if self.eat_word("await") {
            if self.version < 5 {
                return Err("invalid syntax".to_string());
            }
            let value = self.parse_primary()?;
            return Ok(build_node("Await", &[value], &[]));
        }
        let mut value = self.parse_atom()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('(') => {
                    self.position += 1;
                    value = self.parse_call(value)?;
                }
                Some('[') => {
                    self.position += 1;
                    let slice = self.parse_subscript()?;
                    value = build_node("Subscript", &[value, slice], &[]);
                }
                Some('.') => {
                    self.position += 1;
                    self.skip_ws();
                    let Some(name) = self.parse_identifier() else {
                        return Err("expected an attribute name after '.'".to_string());
                    };
                    let attr = value::str_alloc(name);
                    value = build_node("Attribute", &[value, attr], &[]);
                }
                _ => break,
            }
        }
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
                    return Ok(build_node("Tuple", &[value::list_new(Vec::new())], &[]));
                }
                let first = self.parse_test()?;
                self.skip_ws();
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
                    Ok(build_node("Tuple", &[value::list_new(items)], &[]))
                } else {
                    self.expect(')')?;
                    Ok(first)
                }
            }
            Some('[') => {
                self.position += 1;
                self.skip_ws();
                if self.eat(']') {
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
                Ok(build_node("Starred", &[value], &[]))
            }
            Some(quote) if quote == '\'' || quote == '"' => {
                let mut text = self.parse_string()?;
                loop {
                    self.skip_ws();
                    match self.peek() {
                        Some(next) if next == '\'' || next == '"' => {
                            text.push_str(&self.parse_string()?);
                        }
                        _ => break,
                    }
                }
                Ok(build_node("Constant", &[value::str_alloc(text)], &[]))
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
                    "and" | "or" | "not" | "in" | "is" | "if" | "else" | "for" | "lambda"
                    | "async" | "await" => Err(format!("unexpected keyword {name:?}")),
                    _ => Ok(build_node("Name", &[value::str_alloc(name)], &[])),
                }
            }
            Some(other) => Err(format!("unexpected character {other:?}")),
        }
    }

    fn parse_call(&mut self, function: i64) -> Result<i64, String> {
        let mut args = Vec::new();
        let mut keywords = Vec::new();
        loop {
            self.skip_ws();
            if self.eat(')') {
                break;
            }
            if self.eat_str("**") {
                let value = self.parse_test()?;
                keywords.push(build_node("keyword", &[NONE, value], &[]));
            } else if self.eat_str("*") {
                let value = self.parse_test()?;
                args.push(build_node("Starred", &[value], &[]));
            } else if let Some(name) = self.peek_keyword_argument() {
                let _ = self.parse_identifier();
                self.skip_ws();
                self.expect('=')?;
                let value = self.parse_test()?;
                let name_value = value::str_alloc(name);
                keywords.push(build_node("keyword", &[name_value, value], &[]));
            } else {
                args.push(self.parse_test()?);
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
        loop {
            self.skip_ws();
            let item = self.parse_subscript_item()?;
            items.push(item);
            self.skip_ws();
            if self.eat(']') {
                break;
            }
            self.expect(',')?;
            self.skip_ws();
            if self.eat(']') {
                break;
            }
        }
        if items.len() == 1 {
            Ok(items[0])
        } else {
            Ok(build_node("Tuple", &[value::list_new(items)], &[]))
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

    fn parse_string(&mut self) -> Result<String, String> {
        let Some(quote) = self.advance() else {
            return Err("unterminated string literal".to_string());
        };
        let triple = self.peek() == Some(quote) && self.peek_at(1) == Some(quote);
        if triple {
            self.position += 2;
        }
        let mut text = String::new();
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
                let Some(escaped) = self.advance() else {
                    return Err("unterminated escape sequence".to_string());
                };
                text.push(match escaped {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '0' => '\0',
                    'a' => '\u{7}',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'v' => '\u{b}',
                    '\\' => '\\',
                    '\'' => '\'',
                    '"' => '"',
                    'x' => self.parse_hex_escape(2)?,
                    'u' => self.parse_hex_escape(4)?,
                    'U' => self.parse_hex_escape(8)?,
                    other => other,
                });
            } else {
                text.push(ch);
            }
        }
        Ok(text)
    }

    /// Parses an f-string literal starting at its opening quote.
    ///
    /// Only literal text and `{expression}` replacement fields are accepted;
    /// conversions and format specs are outside the runtime AST subset.
    fn parse_fstring(&mut self, quote: char) -> Result<i64, String> {
        self.position += 1;
        let triple = self.peek() == Some(quote) && self.peek_at(1) == Some(quote);
        if triple {
            self.position += 2;
        }
        let mut values = Vec::new();
        let mut literal = String::new();
        loop {
            let Some(ch) = self.advance() else {
                return Err("unterminated f-string literal".to_string());
            };
            if ch == quote {
                if !triple {
                    break;
                }
                if self.peek() == Some(quote) && self.peek_at(1) == Some(quote) {
                    self.position += 2;
                    break;
                }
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
        char::from_u32(code).ok_or_else(|| "invalid escape code point".to_string())
    }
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

const PREC_OR: u8 = 1;
const PREC_AND: u8 = 2;
const PREC_NOT: u8 = 3;
const PREC_CMP: u8 = 4;
const PREC_BOR: u8 = 5;
const PREC_BXOR: u8 = 6;
const PREC_BAND: u8 = 7;
const PREC_SHIFT: u8 = 8;
const PREC_SUM: u8 = 9;
const PREC_TERM: u8 = 10;
const PREC_FACTOR: u8 = 11;
const PREC_POWER: u8 = 12;
const PREC_ATOM: u8 = 13;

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
    match render(node, 0) {
        Ok(text) => value::str_alloc(text),
        Err(message) => exc::raise_with_message(NOT_IMPLEMENTED_ERROR, &message),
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
    if precedence < min_precedence {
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
        "Expression" => (render(field(node, "body"), 0)?, 0),
        "Module" => {
            if let Some(source) = value::as_str(field(node, "_source")) {
                return Ok((source.to_string(), 0));
            }
            let mut parts = Vec::new();
            for statement in value::as_list(field(node, "body")).unwrap_or(&[]) {
                match node_name(*statement) {
                    Some("Expr") => parts.push(render(field(*statement, "value"), 0)?),
                    _ => {
                        return Err(format!(
                            "ast.unparse() does not support module node {}",
                            node_name(*statement).unwrap_or("?")
                        ))
                    }
                }
            }
            (parts.join("\n"), 0)
        }
        "Expr" => (render(field(node, "value"), 0)?, 0),
        "Name" => match value::as_str(field(node, "id")) {
            Some(id) => (id.to_string(), PREC_ATOM),
            None => return Err("ast.Name is missing its id".to_string()),
        },
        "Constant" => (value::repr(field(node, "value")), PREC_ATOM),
        "Attribute" => {
            let value_text = render(field(node, "value"), PREC_ATOM)?;
            let Some(attr) = value::as_str(field(node, "attr")) else {
                return Err("ast.Attribute is missing its attr".to_string());
            };
            (format!("{value_text}.{attr}"), PREC_ATOM)
        }
        "Subscript" => {
            let value_text = render(field(node, "value"), PREC_ATOM)?;
            let slice = field(node, "slice");
            let slice_text = match node_name(slice) {
                Some("Slice") => render_slice(slice)?,
                _ => render(slice, 0)?,
            };
            (format!("{value_text}[{slice_text}]"), PREC_ATOM)
        }
        "Call" => {
            let function = render(field(node, "func"), PREC_ATOM)?;
            let mut parts = Vec::new();
            for argument in value::as_list(field(node, "args")).unwrap_or(&[]) {
                parts.push(render(*argument, 0)?);
            }
            for keyword in value::as_list(field(node, "keywords")).unwrap_or(&[]) {
                parts.push(render_keyword(*keyword)?);
            }
            (format!("{function}({})", parts.join(", ")), PREC_ATOM)
        }
        "keyword" => return Err("ast.keyword cannot be rendered outside a call".to_string()),
        "Tuple" | "List" | "Set" => render_sequence(name, node)?,
        "Dict" => render_dict(node)?,
        "Slice" => return Err("ast.Slice cannot be rendered outside a subscript".to_string()),
        "Starred" => (
            format!("*{}", render(field(node, "value"), PREC_FACTOR)?),
            PREC_FACTOR,
        ),
        "BinOp" => render_binop(node)?,
        "UnaryOp" => render_unary(node)?,
        "BoolOp" => render_boolop(node)?,
        "Compare" => render_compare(node)?,
        "IfExp" => {
            let test = render(field(node, "test"), PREC_OR)?;
            let body = render(field(node, "body"), 0)?;
            let orelse = render(field(node, "orelse"), 0)?;
            (format!("{body} if {test} else {orelse}"), PREC_OR)
        }
        "TemplateStr" => render_template_str(node)?,
        "Interpolation" => {
            return Err(
                "ast.Interpolation cannot be rendered outside a template string".to_string(),
            )
        }
        other => {
            return Err(format!(
                "ast.unparse() does not support the '{other}' node in Hydro"
            ))
        }
    };
    Ok(result)
}

/// Appends literal t-string text, doubling braces exactly like CPython's
/// `escape_braces` so the result parses back to the same literal.
fn push_template_literal(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '{' => out.push_str("{{"),
            '}' => out.push_str("}}"),
            other => out.push(other),
        }
    }
}

/// Renders `ast.TemplateStr(values=[...])` as a `t'...'` literal.
///
/// The body (constants with doubled braces, interpolations expanded) is
/// quoted with the runtime's Python `repr` for `str`, matching CPython's
/// `append_repr` of the assembled body.
fn render_template_str(node: i64) -> Result<(String, u8), String> {
    let values = value::as_list(field(node, "values")).unwrap_or(&[]);
    let mut body = String::new();
    for item in values {
        match node_name(*item) {
            Some("Constant") => match value::as_str(field(*item, "value")) {
                Some(text) => push_template_literal(&mut body, text),
                None => {
                    return Err(
                        "ast.TemplateStr only accepts str constants; non-str constants are \
                         not representable in a t-string"
                            .to_string(),
                    )
                }
            },
            Some("Interpolation") => body.push_str(&render_interpolation(*item)?),
            Some(other) => {
                return Err(format!(
                    "ast.TemplateStr cannot contain the '{other}' node in Hydro"
                ))
            }
            None => return Err("ast.TemplateStr has a non-AST value".to_string()),
        }
    }
    Ok((format!("t{}", value::quote_str(&body)), PREC_ATOM))
}

/// One `{expression!conversion:format_spec}` replacement field.
fn render_interpolation(node: i64) -> Result<String, String> {
    let Some(expression) = value::as_str(field(node, "str")) else {
        return Err("ast.Interpolation is missing its str field".to_string());
    };
    let mut out = String::from("{");
    out.push_str(expression);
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
        render_format_spec(format_spec, &mut out)?;
    }
    out.push('}');
    Ok(out)
}

/// Renders an interpolation format spec (literal text / joined string) into
/// `out`, doubling braces in literal fragments.
fn render_format_spec(node: i64, out: &mut String) -> Result<(), String> {
    match node_name(node) {
        Some("Constant") => match value::as_str(field(node, "value")) {
            Some(text) => {
                push_template_literal(out, text);
                Ok(())
            }
            None => Err("ast format spec constants must be str".to_string()),
        },
        Some("JoinedStr") => {
            for item in value::as_list(field(node, "values")).unwrap_or(&[]) {
                match node_name(*item) {
                    Some("Constant") => match value::as_str(field(*item, "value")) {
                        Some(text) => push_template_literal(out, text),
                        None => return Err("ast format spec constants must be str".to_string()),
                    },
                    Some(other) => {
                        return Err(format!(
                            "ast format spec cannot contain the '{other}' node in Hydro"
                        ))
                    }
                    None => return Err("ast format spec has a non-AST value".to_string()),
                }
            }
            Ok(())
        }
        Some(other) => Err(format!(
            "ast format spec cannot contain the '{other}' node in Hydro"
        )),
        None => Err("ast format spec is not an AST node".to_string()),
    }
}

fn render_slice(node: i64) -> Result<String, String> {
    let mut text = String::new();
    let lower = field(node, "lower");
    if lower != NONE {
        text.push_str(&render(lower, 0)?);
    }
    text.push(':');
    let upper = field(node, "upper");
    if upper != NONE {
        text.push_str(&render(upper, 0)?);
    }
    let step = field(node, "step");
    if step != NONE {
        text.push(':');
        text.push_str(&render(step, 0)?);
    }
    Ok(text)
}

fn render_keyword(node: i64) -> Result<String, String> {
    let value_text = render(field(node, "value"), 0)?;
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

fn render_sequence(name: &str, node: i64) -> Result<(String, u8), String> {
    let items = value::as_list(field(node, "elts")).unwrap_or(&[]);
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        parts.push(render(*item, 0)?);
    }
    let body = parts.join(", ");
    let (open, close) = match name {
        "List" => ('[', ']'),
        "Set" => ('{', '}'),
        _ => ('(', ')'),
    };
    let trailing = if name == "Tuple" && parts.len() == 1 {
        ","
    } else {
        ""
    };
    Ok((format!("{open}{body}{trailing}{close}"), PREC_ATOM))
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
            parts.push(format!("**{}", render(*value, 0)?));
        } else {
            parts.push(format!("{}: {}", render(*key, 0)?, render(*value, 0)?));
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
        (PREC_ATOM, PREC_POWER)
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
    for value in value::as_list(field(node, "values")).unwrap_or(&[]) {
        parts.push(render(*value, precedence)?);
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
        char::from_u32(code).ok_or_else(|| "invalid Unicode escape".to_string())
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

