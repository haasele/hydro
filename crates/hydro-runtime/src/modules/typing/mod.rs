#![allow(clippy::needless_borrow, clippy::question_mark)]
//! `typing`: importable placeholders for the typing names used by the
//! supported corpus.
//!
//! Type annotations are consumed by the frontend and the runtime never
//! introspects these values. Generic aliases and special forms are empty
//! native classes: classes are subscriptable in Hydro, so runtime-evaluated
//! aliases such as `CellSpan = Tuple[int, int, int]` produce a value instead
//! of failing on `None[...]`. No generic substitution or `isinstance`
//! semantics are attached; annotations themselves are not evaluated.
//! `TYPE_CHECKING` is `False`, which keeps guarded imports from running.
//!
//! The generic builtin classes (`tuple`, `list`, `dict`, `set`, `frozenset`
//! and `type`) are function values at runtime, so their subscription
//! (`tuple[int, ...]`, `list[str]`, `dict[str, int]`, `type[int]`) is served
//! by [`builtin_generic_subscript`]: it builds a `_GenericAlias` carrying
//! `__origin__`/`__args__` and rendering like CPython's `types.GenericAlias`
//! (`tuple[int, ...]`). Any other builtin value (`print[int]`) still raises
//! `TypeError`.
//!
//! `TypeVar`, `ParamSpec` and `TypeVarTuple` are real type-parameter objects:
//! each call allocates a fresh instance carrying the CPython attribute set
//! (`__name__`, `__constraints__`, `__bound__`, the variance flags,
//! `__default__`, `__module__`) and a `~name` representation. A
//! `TypeVarTuple` is iterable like CPython's, yielding `Unpack[Ts]`, so a
//! starred subscript in an alias value evaluates.
//!
//! `TypeAliasType` is a real class too: it backs PEP 695 `type X = expr`
//! statements. Lowering allocates one instance per statement with `__name__`,
//! `__value__`, `__type_params__`, `__parameters__` and `__module__`;
//! `repr` is the alias name, a generic alias is subscriptable, and
//! `types.UnionType` accepts an alias as a `|` member. The value is evaluated
//! eagerly (Hydro has no lazy annotation scope), which is the documented
//! limitation.
//!
//! `NewType` is a real class like CPython 3.10+: `typing.NewType` is the
//! class value (so `isinstance(x, typing.NewType)` works, which is what
//! `typing_inspection.is_newtype` does), and `NewType('UserId', int)` returns
//! a callable instance carrying `__name__`, `__qualname__`, `__supertype__`
//! and `__module__`. The instance call is the identity (`_typing._idfunc`),
//! and `typing_extensions.NewType` shares the class because it aliases the
//! module attribute.
//!
//! `no_type_check(arg)` is the identity decorator that stamps
//! `__no_type_check__` on a callable (recursively over a class's own methods
//! and nested classes) and returns it unchanged; native callables and scalars
//! reject the assignment with `AttributeError`, like CPython.
//! `no_type_check_decorator(decorator)` is the deprecated wrapper that applies
//! the same marking to another decorator's result (CPython removes it in
//! 3.15). `typing.__all__` is built from the central spec, so the public
//! export list tracks the module surface.
//!
//! PEP 695 generic classes work through the same machinery: a
//! `class C[T]:` statement stores its parameter tuple as `__type_params__` on
//! the class, and `C[int]` builds a `_GenericAlias` over the class through
//! [`generic_class_subscript`], so `get_origin`/`get_args`/`__parameters__`
//! and the alias repr agree with CPython. Class creation specializes such an
//! alias base to its origin (`class D(C[int])`), and a subclass inherits the
//! parameters like CPython's inherited `__class_getitem__`.
//!
//! `Literal[...]`, `Union[...]`, `Optional[...]` and `Annotated[...]` are
//! special forms with truthful runtime metadata, because pydantic and
//! `typing_inspection` introspect them:
//!
//! * `Literal[a, b].__args__` is the flattened, `(value, type)`-deduplicated
//!   tuple of literal values, nested `Literal` forms included;
//! * `Union[a, b]` follows CPython 3.14's unified `typing.Union` and builds a
//!   native union value (`a | b`) with flattened, deduplicated members;
//!   `Optional[T]` is `Union[T, None]`;
//! * `Annotated[T, m...]` is a `_GenericAlias` whose `__origin__` is `T`,
//!   `__args__` is `(T,)` and `__metadata__` is the flattened annotation
//!   tuple; `get_args` reports `(T, m...)`.
//!
//! The parameterized aliases (`List`, `Dict`, `Tuple`, `Set`, `FrozenSet`,
//! `Type`, `Callable` and the container/ABC aliases) specialise into real
//! `_GenericAlias` values: `typing.List[int]` carries `__origin__ = list`,
//! `__args__ = (int,)` and `__parameters__`, renders as `typing.List[int]`,
//! compares by origin/name/arguments, supports `copy_with`, parameter
//! substitution (`List[T][int]`) and `|` composition. The bare names stay
//! class values because class definitions use them as bases. `Final[T]`,
//! `ClassVar[T]`, `Unpack[T]` and the other single-argument forms build named
//! aliases whose origin is the form itself.
//!
//! All [`CLASSES`] placeholders are identity-stable per heap generation
//! ([`placeholder_class`]): `typing.Literal is typing.Literal` holds, which is
//! what `typing_extensions`/`typing_inspection` identity checks rely on.
//! `ForwardRef`, `TypeAliasType`, `TypeVar`, `ParamSpec` and `TypeVarTuple`
//! are cached the same way because `isinstance` checks and construction must
//! share one identity.
//!
//! Two runtime helpers from CPython 3.14's `typing` are implemented for
//! `annotationlib`:
//!
//! * `_deprecation_warning_for_no_type_params_passed(name)` emits the same
//!   `DeprecationWarning` text CPython uses;
//! * `evaluate_forward_ref(ref, ...)` evaluates a `ForwardRef` whose argument
//!   is a plain (dotted) name against the supplied `locals`/`globals`. Full
//!   expression evaluation needs a runtime compiler Hydro does not have, so a
//!   non-name expression raises a tagged `NotImplementedError` when the helper
//!   is actually called (attribute lookup always succeeds).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use hydro_ir::{Builtin, ParamKind};

use super::ModuleDef;

use crate::container;
use crate::exc::{
    self, ASSERTION_ERROR, ATTRIBUTE_ERROR, DEPRECATION_WARNING, NAME_ERROR, NOT_IMPLEMENTED_ERROR,
    TYPE_ERROR, VALUE_ERROR,
};
use crate::heap;
use crate::methods;
use crate::value::{self, FALSE, NONE, TRUE};

/// `@overload` stubs registered for `typing.get_overloads`.
///
/// CPython keys the registry by `(filename, qualname, firstlineno)` from the
/// decorated function's code object. Hydro functions carry no code provenance,
/// so the key is `(__module__ if assigned, __qualname__)`; overloads and their
/// implementation share the definition name, which is exactly the lookup
/// `get_overloads(implementation)` performs. Entries are rooted so the
/// collector cannot free a stub that only the registry names, and the
/// generation tag discards values from an earlier heap.
struct OverloadRegistry {
    generation: u64,
    entries: HashMap<(String, String), Vec<i64>>,
}

static OVERLOADS: LazyLock<Mutex<OverloadRegistry>> = LazyLock::new(|| {
    Mutex::new(OverloadRegistry {
        generation: 0,
        entries: HashMap::new(),
    })
});

/// Locks the registry, dropping entries that name a previous heap generation.
fn overload_registry() -> std::sync::MutexGuard<'static, OverloadRegistry> {
    let mut registry = OVERLOADS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let generation = heap::generation();
    if registry.generation != generation {
        registry.entries.clear();
        registry.generation = generation;
    }
    registry
}

/// Registry key of a function value: its assigned `__module__` plus
/// `__qualname__` (the definition name when no qualname was assigned).
fn overload_key(function: i64) -> (String, String) {
    let module = value::function_module(function)
        .and_then(value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    (module, value::function_qualname(function))
}

/// Generation-tagged cache for the native `ForwardRef` class.
struct ForwardRefState {
    generation: u64,
    class: i64,
}

static FORWARD_REF: LazyLock<Mutex<Option<ForwardRefState>>> = LazyLock::new(|| Mutex::new(None));

/// `typing.ForwardRef` as a real class value.
///
/// The class is what `isinstance(x, typing.ForwardRef)` needs; the module
/// lookup returns it for the function spec that makes `typing.ForwardRef(arg)`
/// compile. Construction is served by [`new_forward_ref`] and by the native
/// `__init__` used for indirect calls.
pub(crate) fn class_value(module: &str, name: &str) -> Option<i64> {
    if module != "typing" {
        return None;
    }
    match name {
        "ForwardRef" => Some(forward_ref_class()),
        // `ParamSpec`, `TypeVar` and `TypeVarTuple` are declared as module
        // functions so calls lower as module calls, but the attribute value
        // itself is the cached class (`isinstance`, `from typing import
        // ParamSpec` and subclassing all need it).
        "ParamSpec" | "TypeVarTuple" => Some(typevar_like_class(name)),
        "TypeVar" => Some(typevar_class()),
        // `NewType` is declared as a module function so calls lower as module
        // calls, but the attribute value is the real class: CPython 3.10+
        // makes `typing.NewType` a class and `typing_inspection.is_newtype`
        // (pydantic) is an `isinstance` check against it.
        "NewType" => Some(newtype_class()),
        // The call form is declared as a module function so keyword calls
        // lower as module calls, but the attribute value must stay the real
        // class: `isinstance(x, typing._ConcatenateGenericAlias)` and
        // `super(typing._ConcatenateGenericAlias, self)` both need it.
        "_ConcatenateGenericAlias" => Some(cached_class("_ConcatenateGenericAlias")),
        _ => None,
    }
}

/// Generation-tagged cache for the native `NewType` class.
struct NewTypeState {
    generation: u64,
    class: i64,
}

static NEWTYPE: LazyLock<Mutex<Option<NewTypeState>>> = LazyLock::new(|| Mutex::new(None));

/// A native method function with a declared signature and a full-entry
/// trampoline, the shape the shared binder dispatches (`call_bound_entry`
/// checks `function_signature`/`function_full_entry`). The function name is
/// internal, so it needs no module spec.
fn entry_method(name: &'static str, parameters: &[&str], entry: usize) -> i64 {
    let signature = parameters
        .iter()
        .map(|parameter| value::ParamMeta {
            name: (*parameter).to_string(),
            kind: ParamKind::Positional,
            default: None,
        })
        .collect();
    let function = value::native_function_new("typing", name, usize::MAX);
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry);
    function
}

/// `typing.NewType` as a real class value, like CPython 3.10+.
///
/// The class is what `isinstance(x, typing.NewType)` needs (pydantic's
/// `typing_inspection.is_newtype`); construction returns an instance carrying
/// `__name__`, `__qualname__`, `__supertype__` and `__module__`, and the
/// instance stays callable as the identity function, matching CPython's
/// `_typing._idfunc`.
fn newtype_class() -> i64 {
    let generation = heap::generation();
    {
        let guard = NEWTYPE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = guard.as_ref() {
            if state.generation == generation {
                heap::add_thread_root(state.class);
                return state.class;
            }
        }
    }
    let init = entry_method(
        "_newtype_init",
        &["self", "name", "tp"],
        init_newtype as *const () as usize,
    );
    let call = entry_method(
        "_newtype_call",
        &["self", "x"],
        call_newtype as *const () as usize,
    );
    let repr = entry_method(
        "_newtype_repr",
        &["self"],
        repr_newtype as *const () as usize,
    );
    let roots = heap::root_values(&[init, call, repr]);
    let class = value::class_new(
        "NewType".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init),
            ("__call__".to_string(), call),
            ("__repr__".to_string(), repr),
        ],
    );
    heap::release_roots(roots);
    heap::add_thread_root(class);
    *NEWTYPE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(NewTypeState { generation, class });
    class
}

/// `NewType(name, tp)`: the shared construction behind the class call (which
/// runs `__init__` through the binder) and the module-call dispatch.
fn new_newtype(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > 2 {
        return type_error(&format!(
            "NewType() takes at most 2 positional arguments ({} given)",
            args.len()
        ));
    }
    let mut name = args.first().copied();
    let mut supertype = args.get(1).copied();
    for (keyword, item) in keywords {
        match keyword.as_str() {
            "name" => {
                if name.is_some() {
                    return type_error("NewType() got multiple values for argument 'name'");
                }
                name = Some(*item);
            }
            "tp" => {
                if supertype.is_some() {
                    return type_error("NewType() got multiple values for argument 'tp'");
                }
                supertype = Some(*item);
            }
            other => {
                return type_error(&format!(
                    "NewType() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    let Some(name) = name else {
        return type_error("NewType() missing required argument 'name' (pos 1)");
    };
    let Some(supertype) = supertype else {
        return type_error("NewType() missing required argument 'tp' (pos 2)");
    };
    // The caller may pass a Rust-side buffer (a module-call dispatcher or a
    // unit test), which the conservative collector does not scan.
    let roots = heap::root_values(&[name, supertype]);
    let class = newtype_class();
    let class_roots = heap::root_values(&[class]);
    let instance = value::instance_new(class);
    let instance_roots = heap::root_values(&[instance]);
    let status = populate_newtype(instance, name, supertype);
    heap::release_roots(instance_roots);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    if status != NONE || exc::pending() {
        NONE
    } else {
        instance
    }
}

/// Native `NewType.__init__(self, name, tp)`: stores the CPython attribute
/// set. `__module__` is the defining frame's module (CPython's `_caller()`),
/// falling back to `__main__` when no generated activation is on the stack.
extern "C" fn init_newtype(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes one slot per declared parameter.
    let instance = unsafe { *argv };
    let name = unsafe { *argv.add(1) };
    let supertype = unsafe { *argv.add(2) };
    populate_newtype(instance, name, supertype)
}

fn populate_newtype(instance: i64, name: i64, supertype: i64) -> i64 {
    let Some(text) = value::as_str(name) else {
        return type_error(&format!(
            "NewType() argument 1 must be a string, not {}",
            value::type_name(name)
        ));
    };
    let roots = heap::root_values(&[instance, name, supertype]);
    let qualname = value::str_alloc(text.to_string());
    let qualname_roots = heap::root_values(&[qualname]);
    // CPython keeps the last dotted component as `__name__` and the full
    // string as `__qualname__`.
    let short = text.rsplit('.').next().unwrap_or(text);
    let short_name = value::str_alloc(short.to_string());
    let short_roots = heap::root_values(&[short_name]);
    let module = exc::frame_module_at(0).unwrap_or_else(|| "__main__".to_string());
    let module = value::str_alloc(module);
    value::instance_setattr(instance, "__qualname__".to_string(), qualname);
    value::instance_setattr(instance, "__name__".to_string(), short_name);
    value::instance_setattr(instance, "__supertype__".to_string(), supertype);
    value::instance_setattr(instance, "__module__".to_string(), module);
    heap::release_roots(short_roots);
    heap::release_roots(qualname_roots);
    heap::release_roots(roots);
    NONE
}

/// Native `NewType.__call__(self, x)`: CPython's `_idfunc`, the identity.
extern "C" fn call_newtype(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` followed by the one declared argument.
    unsafe { *argv.add(1) }
}

/// Native `NewType.__repr__(self)`: `<module>.<qualname>`.
extern "C" fn repr_newtype(argv: *const i64) -> i64 {
    // SAFETY: the binder passes `self` first.
    let instance = unsafe { *argv };
    let module = value::instance_attr(instance, "__module__")
        .and_then(value::as_str)
        .unwrap_or("__main__");
    let qualname = value::instance_attr(instance, "__qualname__")
        .and_then(value::as_str)
        .unwrap_or("NewType");
    value::str_alloc(format!("{module}.{qualname}"))
}

fn forward_ref_class() -> i64 {
    let generation = heap::generation();
    {
        let guard = FORWARD_REF
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = guard.as_ref() {
            if state.generation == generation {
                heap::add_thread_root(state.class);
                return state.class;
            }
        }
    }
    let mut signature = Vec::with_capacity(7);
    signature.push(value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    });
    for (name, default) in [
        ("arg", None),
        ("module", Some(NONE)),
        ("owner", Some(NONE)),
        ("is_argument", Some(TRUE)),
        ("is_class", Some(FALSE)),
    ] {
        signature.push(value::ParamMeta {
            name: name.to_string(),
            kind: ParamKind::Positional,
            default,
        });
    }
    signature.push(value::ParamMeta {
        name: "kwargs".to_string(),
        kind: ParamKind::KwArg,
        default: Some(NONE),
    });
    let init = value::native_function_new("typing", "_forward_ref_init", usize::MAX);
    value::function_set_signature(init, signature);
    value::function_set_full_entry(init, init_forward_ref as *const () as usize);
    let repr = entry_method(
        "_forward_ref_repr",
        &["self"],
        forward_ref_repr_entry as *const () as usize,
    );
    let class = value::class_new(
        "ForwardRef".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init),
            ("__repr__".to_string(), repr),
        ],
    );
    heap::add_thread_root(class);
    let slots = [
        "__forward_module__",
        "__forward_arg__",
        "__forward_code__",
        "__forward_evaluated__",
        "__forward_value__",
        "__forward_is_argument__",
        "__forward_is_class__",
        "__forward_module__",
    ]
    .map(|name| value::str_alloc(name.to_string()));
    let slots = value::tuple_new(slots.to_vec());
    value::class_set_attr(class, "__slots__".to_string(), slots);
    *FORWARD_REF
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(ForwardRefState { generation, class });
    class
}

/// `ForwardRef.__repr__`: `ForwardRef('int')`, plus the optional
/// `module`/`is_class`/`owner` metadata CPython appends.
extern "C" fn forward_ref_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` first.
    let instance = unsafe { *argv };
    let arg = value::instance_attr(instance, "__forward_arg__").unwrap_or(NONE);
    let mut text = format!("ForwardRef({})", value::repr(arg));
    if let Some(module) = value::instance_attr(instance, "__forward_module__") {
        if module != NONE {
            text.push_str(&format!(", module={}", value::repr(module)));
        }
    }
    if value::instance_attr(instance, "__forward_is_class__") == Some(TRUE) {
        text.push_str(", is_class=True");
    }
    if let Some(owner) = value::instance_attr(instance, "__owner__") {
        if owner != NONE {
            text.push_str(&format!(", owner={}", value::repr(owner)));
        }
    }
    text.push(')');
    value::str_alloc(text)
}

/// Native `ForwardRef.__init__(self, arg, module=None, owner=None,
/// is_argument=True, is_class=False, **kwargs)`.
extern "C" fn init_forward_ref(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes one slot per declared parameter.
    let instance = unsafe { *argv };
    let arg = unsafe { *argv.add(1) };
    let module = unsafe { *argv.add(2) };
    let owner = unsafe { *argv.add(3) };
    let is_argument = unsafe { *argv.add(4) };
    let is_class = unsafe { *argv.add(5) };
    populate_forward_ref(instance, arg, module, owner, is_argument, is_class)
}

/// Stores the CPython `ForwardRef` attributes on a fresh instance.
fn populate_forward_ref(
    instance: i64,
    arg: i64,
    module: i64,
    owner: i64,
    is_argument: i64,
    is_class: i64,
) -> i64 {
    let Some(text) = value::as_str(arg) else {
        return type_error(&format!(
            "Forward reference must be a string -- got {}",
            value::repr(arg)
        ));
    };
    let arg_value = value::str_alloc(text.to_string());
    let roots = heap::root_values(&[instance, arg_value, module, owner, is_argument, is_class]);
    for (name, item) in [
        ("__arg__", arg_value),
        ("__forward_arg__", arg_value),
        ("__forward_module__", module),
        ("__owner__", owner),
        ("__forward_is_argument__", is_argument),
        ("__forward_is_class__", is_class),
        ("__globals__", NONE),
        ("__extra_names__", NONE),
        ("__cell__", NONE),
        ("__code__", NONE),
        ("__ast_node__", NONE),
        ("__resolved_str_cache__", NONE),
    ] {
        value::instance_setattr(instance, name.to_string(), item);
    }
    heap::release_roots(roots);
    NONE
}

/// `typing.ForwardRef(arg, *, module=None, owner=None, is_argument=True,
/// is_class=False)` through the module-call path.
fn new_forward_ref(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut arg = args.first().copied();
    let mut module = args.get(1).copied().unwrap_or(NONE);
    let mut owner = args.get(2).copied().unwrap_or(NONE);
    let mut is_argument = args.get(3).copied().unwrap_or(TRUE);
    let mut is_class = args.get(4).copied().unwrap_or(FALSE);
    if args.len() > 5 {
        return type_error("ForwardRef() takes at most 5 positional arguments");
    }
    for (keyword, item) in keywords {
        let item = *item;
        match keyword.as_str() {
            "arg" => arg = Some(item),
            "module" => module = item,
            "owner" => owner = item,
            "is_argument" => is_argument = item,
            "is_class" => is_class = item,
            other => {
                return type_error(&format!(
                    "ForwardRef() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    let Some(arg) = arg else {
        return type_error("ForwardRef() missing required argument 'arg'");
    };
    for (name, item) in [("is_argument", is_argument), ("is_class", is_class)] {
        if item != TRUE && item != FALSE {
            return type_error(&format!("ForwardRef() {name} must be a bool"));
        }
    }
    let instance = value::instance_new(forward_ref_class());
    let result = populate_forward_ref(instance, arg, module, owner, is_argument, is_class);
    if exc::pending() {
        return result;
    }
    instance
}

/// Constants materialised as empty native classes: usable as class bases and
/// subscriptable when a library evaluates an alias at runtime.
const CLASSES: &[&str] = &[
    "Annotated",
    "Any",
    "AsyncContextManager",
    "AsyncGenerator",
    "AsyncIterable",
    "AsyncIterator",
    "Awaitable",
    "BinaryIO",
    "Callable",
    "ChainMap",
    "ClassVar",
    "Collection",
    "Concatenate",
    "ContextManager",
    "Coroutine",
    "Counter",
    "DefaultDict",
    "Deque",
    "Dict",
    "Doc",
    "Final",
    "ForwardRef",
    "FrozenSet",
    "Generator",
    "Generic",
    "IO",
    "Iterable",
    "Iterator",
    "Hashable",
    "Reversible",
    "Sized",
    "Container",
    "AbstractSet",
    "MutableSet",
    "MutableMapping",
    "MutableSequence",
    "MappingView",
    "KeysView",
    "ItemsView",
    "ValuesView",
    "List",
    "Literal",
    "LiteralString",
    "Mapping",
    "Match",
    "NamedTuple",
    "Never",
    "NoReturn",
    "NotRequired",
    "Optional",
    "OrderedDict",
    "Pattern",
    "Protocol",
    "ReadOnly",
    "Required",
    "Self",
    "Sequence",
    "Set",
    "SupportsAbs",
    "SupportsBytes",
    "SupportsComplex",
    "SupportsFloat",
    "SupportsIndex",
    "SupportsInt",
    "SupportsRound",
    "Text",
    "TextIO",
    "Tuple",
    "Type",
    "TypeAlias",
    "TypeForm",
    "TypeGuard",
    "TypeIs",
    "TypedDict",
    "Union",
    "Unpack",
];

/// CPython `typing` internals that `typing_extensions` subclasses or checks
/// with `isinstance`. These are cached (identity-stable) classes; they carry
/// no runtime behaviour of their own, exactly like the placeholders above.
const CACHED_CLASSES: &[&str] = &[
    "ParamSpecArgs",
    "ParamSpecKwargs",
    "_AnnotatedAlias",
    "_BaseGenericAlias",
    "_ConcatenateGenericAlias",
    "_Final",
    "_GenericAlias",
    "_NotIterable",
    "_ProtocolMeta",
    "_SpecialForm",
    "_SpecialFrom",
    "_SpecialGenericAlias",
    "_TypeVarLikeMeta",
    "_TypedDictMeta",
    "_UnionGenericAlias",
    "_UnionGenericAliasMeta",
];

/// `typing.EXCLUDED_ATTRIBUTES`: names `inspect.getmembers` must ignore on a
/// protocol class (CPython 3.14's `_TYPING_INTERNALS | _SPECIAL_NAMES |
/// {'_MutableMapping__marker'}`).
const EXCLUDED_ATTRIBUTES: &[&str] = &[
    "__annotate__",
    "__annotate_func__",
    "__annotations__",
    "__annotations_cache__",
    "__abstractmethods__",
    "__class_getitem__",
    "__dict__",
    "__doc__",
    "__firstlineno__",
    "__init__",
    "__match_args__",
    "__module__",
    "__new__",
    "__non_callable_proto_members__",
    "__orig_bases__",
    "__orig_class__",
    "__parameters__",
    "__protocol_attrs__",
    "__slots__",
    "__static_attributes__",
    "__subclasshook__",
    "__type_params__",
    "__weakref__",
    "_MutableMapping__marker",
    "_is_protocol",
    "_is_runtime_protocol",
];

/// `typing._prohibited`: attributes `NamedTuple` class syntax rejects.
const PROHIBITED_ATTRIBUTES: &[&str] = &[
    "__getnewargs__",
    "__init__",
    "__new__",
    "__slots__",
    "_asdict",
    "_field_defaults",
    "_fields",
    "_make",
    "_replace",
    "_source",
];

/// `typing._ASSERT_NEVER_REPR_MAX_LENGTH`.
const ASSERT_NEVER_REPR_MAX_LENGTH: i64 = 100;

/// `typing.ParamSpecArgs` / `typing.ParamSpecKwargs`: the classes of `P.args`
/// and `P.kwargs`. Instances carry `__origin__` (the `ParamSpec`) and render
/// as `~P.args` / `~P.kwargs`, matching CPython.
fn paramspec_arg_class(kind: &str) -> i64 {
    let name = if kind == "args" {
        "ParamSpecArgs"
    } else {
        "ParamSpecKwargs"
    };
    let repr = entry_method(
        "_paramspec_arg_repr",
        &["self"],
        paramspec_arg_repr_entry as *const () as usize,
    );
    value::class_new(name.to_string(), NONE, vec![("__repr__".to_string(), repr)])
}

extern "C" fn paramspec_arg_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` first.
    let instance = unsafe { *argv };
    let origin = value::instance_attr(instance, "__origin__").unwrap_or(NONE);
    let name = value::instance_attr(origin, "__name__")
        .and_then(value::as_str)
        .unwrap_or("?");
    let suffix = if value::instance_class_name(instance) == Some("ParamSpecKwargs") {
        "kwargs"
    } else {
        "args"
    };
    value::str_alloc(format!("~{name}.{suffix}"))
}

/// An identity-stable empty class cached under `typing.<name>`.
fn cached_class(name: &str) -> i64 {
    let key = format!("typing.{name}");
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return cached;
    }
    let class = match name {
        "_ConcatenateGenericAlias" => concatenate_generic_alias_class(),
        "_GenericAlias" => generic_alias_class(),
        "ParamSpecArgs" => paramspec_arg_class("args"),
        "ParamSpecKwargs" => paramspec_arg_class("kwargs"),
        _ => {
            // Like every class defined by `typing`, report the owning module.
            // `doctest` and `inspect` read `__module__` from each class in a
            // module's namespace.
            let class = value::class_new(name.to_string(), NONE, Vec::new());
            let module = value::str_alloc("typing".to_string());
            let roots = heap::root_values(&[class, module]);
            value::class_set_attr(class, "__module__".to_string(), module);
            heap::release_roots(roots);
            class
        }
    };
    crate::core::globals::registry_set(&key, class);
    class
}

/// One typing placeholder from [`CLASSES`], identity-stable per heap
/// generation.
///
/// CPython exposes `typing.Literal` and friends as module singletons, and
/// `typing_inspection`/pydantic compare `get_origin(alias)` against the module
/// attribute with `is` (`typing_objects.is_literal`, `is_union`,
/// `is_annotated`). Allocating a fresh class per attribute read made those
/// identity checks false, so the placeholder is cached in the runtime
/// registry (a process-wide GC root) and tagged with the heap generation:
/// `hydro_runtime_init`/`heap::reset` free the heap, and a stale cached class
/// from the previous run must never be handed out again.
fn placeholder_class(name: &str) -> i64 {
    let key = format!("typing.placeholder.{name}");
    let generation_key = format!("{key}.generation");
    let generation =
        value::encode_int(i64::try_from(heap::generation()).unwrap_or(i64::MAX)).unwrap_or(NONE);
    if crate::core::globals::registry_get(&generation_key) == Some(generation) {
        if let Some(class) = crate::core::globals::registry_get(&key) {
            return class;
        }
    }
    let class = value::class_new(name.to_string(), NONE, Vec::new());
    let module = value::str_alloc("typing".to_string());
    let roots = heap::root_values(&[class, module]);
    value::class_set_attr(class, "__module__".to_string(), module);
    crate::core::globals::registry_set(&key, class);
    crate::core::globals::registry_set(&generation_key, generation);
    heap::release_roots(roots);
    class
}

/// `typing._GenericAlias`: an alias value carrying `__origin__`/`__args__`
/// and rendering like CPython's aliases (`tuple[int, ...]`, `Vector[int]`).
///
/// The same class backs builtin generic subscriptions (`list[str]`,
/// `dict[str, int]`, `type[int]`); see [`builtin_generic_subscript`].
fn generic_alias_class() -> i64 {
    let render = |name: &'static str| {
        let function = value::native_function_new("typing", name, usize::MAX);
        value::function_set_signature(
            function,
            vec![value::ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            }],
        );
        value::function_set_full_entry(function, generic_alias_repr_entry as *const () as usize);
        function
    };
    value::class_new(
        "_GenericAlias".to_string(),
        NONE,
        vec![
            // `alias(*args, **kwargs)` instantiates the origin, like CPython's
            // `_GenericAlias.__call__`: `Ruler[T]()` constructs `Ruler()` and
            // `list[int]()` constructs a list.
            ("__call__".to_string(), generic_alias_call_method()),
            // `str(list[int])` and `repr(list[int])` are both `list[int]`,
            // like CPython, so interpolation and `print` agree.
            ("__repr__".to_string(), render("_generic_alias_repr")),
            ("__str__".to_string(), render("_generic_alias_str")),
            // `typing.List[int] == typing.List[int]` compares origin/name and
            // arguments rather than object identity, so alias values can be
            // compared, deduplicated and used as `Literal`/`Union` members.
            (
                "__eq__".to_string(),
                entry_method(
                    "_generic_alias_eq",
                    &["self", "other"],
                    alias_eq_entry as *const () as usize,
                ),
            ),
            (
                "__ne__".to_string(),
                entry_method(
                    "_generic_alias_ne",
                    &["self", "other"],
                    alias_ne_entry as *const () as usize,
                ),
            ),
            // `alias[params]` substitutes the alias's remaining parameters;
            // an alias without parameters rejects the subscription, like
            // CPython's `_GenericAlias.__getitem__`.
            (
                "__getitem__".to_string(),
                entry_method(
                    "_generic_alias_getitem",
                    &["self", "index"],
                    alias_getitem_entry as *const () as usize,
                ),
            ),
            // `alias.copy_with((args...))` keeps the origin and the typing
            // spelling (`typing.List[str]`) while replacing the arguments.
            (
                "copy_with".to_string(),
                entry_method(
                    "_generic_alias_copy_with",
                    &["self", "parameters"],
                    alias_copy_with_entry as *const () as usize,
                ),
            ),
            // `typing.List[int] | typing.Tuple[int]` composes into a union
            // even though an alias is not a class value.
            (
                "__or__".to_string(),
                entry_method(
                    "_generic_alias_or",
                    &["self", "other"],
                    alias_or_entry as *const () as usize,
                ),
            ),
            (
                "__ror__".to_string(),
                entry_method(
                    "_generic_alias_ror",
                    &["self", "other"],
                    alias_ror_entry as *const () as usize,
                ),
            ),
            // `class C(Alias)` resolves the alias through PEP 560: the alias
            // reports the origin as its base (and `Generic` for a typing
            // spelling), which is what `types.resolve_bases` and the class
            // creation hook call. `class D(C[int])` therefore records
            // `__orig_bases__ = (C[int],)` while inheriting from `C`.
            (
                "__mro_entries__".to_string(),
                entry_method(
                    "_generic_alias_mro_entries",
                    &["self", "bases"],
                    alias_mro_entries_entry as *const () as usize,
                ),
            ),
            // `iter(alias)` yields the alias marked `__unpacked__` (PEP 646
            // unpacking), matching CPython 3.14's GenericAlias iterator.
            (
                "__iter__".to_string(),
                entry_method(
                    "_generic_alias_iter",
                    &["self"],
                    alias_iter_entry as *const () as usize,
                ),
            ),
            // CPython's `_BaseGenericAlias.__getattr__`: `__name__`/
            // `__qualname__` synthesize from the typing spelling (`_name`) or
            // the origin's name, and other non-dunder names relay to the
            // origin. `typing.Tuple[int].__name__` is `Tuple`.
            (
                "__getattr__".to_string(),
                entry_method(
                    "_generic_alias_getattr",
                    &["self", "name"],
                    alias_getattr_entry as *const () as usize,
                ),
            ),
        ],
    )
}

/// `_GenericAlias.__iter__`: yields one copy of this alias marked
/// `__unpacked__`, which renders as `*tuple[int]` (or
/// `typing.Unpack[typing.List[int]]` for a typing alias).
extern "C" fn alias_iter_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self`.
    let alias = unsafe { *argv };
    let class = value::instance_class_value(alias).unwrap_or_else(|| cached_class("_GenericAlias"));
    let unpacked = value::instance_new(class);
    let roots = heap::root_values(&[alias, unpacked]);
    for attribute in ["__origin__", "__args__", "__parameters__", "_name"] {
        if let Some(item) = value::instance_attr(alias, attribute) {
            value::instance_setattr(unpacked, attribute.to_string(), item);
        }
    }
    value::instance_setattr(unpacked, "__unpacked__".to_string(), TRUE);
    let items = value::tuple_new(vec![unpacked]);
    let result = crate::core::iter::iter_new(items);
    heap::release_roots(roots);
    result
}

/// `_GenericAlias.__getattr__(self, name)`: synthesize `__name__` and
/// `__qualname__` from `_name`/`__origin__`, and relay other non-dunder
/// attributes to the origin, matching `_BaseGenericAlias.__getattr__`.
extern "C" fn alias_getattr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `(self, name)` in order.
    let (instance, name_value) = unsafe { (*argv, *argv.add(1)) };
    let Some(name) = value::as_str(name_value) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "attribute name must be string",
        );
    };
    if name == "__name__" || name == "__qualname__" {
        if let Some(named) = value::instance_attr(instance, "_name") {
            if named != NONE {
                return named;
            }
        }
        let origin = value::instance_attr(instance, "__origin__").unwrap_or(NONE);
        if origin != NONE {
            let fetched = crate::core::methods::getattr(origin, b"__name__".as_ptr(), 8);
            if !crate::exc::pending() {
                return fetched;
            }
            crate::exc::clear();
        }
    } else if !name.starts_with("__") || !name.ends_with("__") {
        let origin = value::instance_attr(instance, "__origin__").unwrap_or(NONE);
        if origin != NONE {
            let fetched = crate::core::methods::getattr(origin, name.as_ptr(), name.len());
            if !crate::exc::pending() {
                return fetched;
            }
            crate::exc::clear();
        }
    }
    crate::exc::raise_with_message(crate::exc::ATTRIBUTE_ERROR, name)
}

/// `_GenericAlias.__call__`: builds the method value with a
/// `(self, *args, **kwargs)` signature so the shared binder packs the call
/// arguments before `generic_alias_call_entry` forwards them to the origin.
fn generic_alias_call_method() -> i64 {
    let signature = vec![
        value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "args".to_string(),
            kind: ParamKind::VarArg,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        },
    ];
    let function = value::native_function_new("typing", "_generic_alias_call", usize::MAX);
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, generic_alias_call_entry as *const () as usize);
    function
}

/// `_GenericAlias.__call__(*args, **kwargs)`: CPython instantiates the alias's
/// origin. The alias keeps the subscripted class in `__origin__`
/// (`Ruler[T]` -> `Ruler`), so the call constructs that class exactly as
/// `Ruler(*args, **kwargs)` would.
extern "C" fn generic_alias_call_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self`, the packed `*args` list and the
    // `**kwargs` dict, in that order.
    let alias = unsafe { *argv };
    let args_value = unsafe { *argv.add(1) };
    let kwargs_value = unsafe { *argv.add(2) };
    let origin = value::instance_attr(alias, "__origin__").unwrap_or(NONE);
    let args: Vec<i64> = value::as_list(args_value)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let keywords: Vec<(String, i64)> = value::as_dict(kwargs_value)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(key, item)| {
                    value::as_str(*key).map(|name| (name.to_string(), *item))
                })
                .collect()
        })
        .unwrap_or_default();
    if origin == NONE {
        return exc::raise_with_message(TYPE_ERROR, "cannot instantiate this typing alias");
    }
    let roots = heap::root_values(&args);
    let result = call_with_keywords(origin, &args, &keywords);
    heap::release_roots(roots);
    result
}

/// Calls `target` with positional arguments and keyword pairs.
fn call_with_keywords(target: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if keywords.is_empty() {
        return crate::builtins::call(target, args.len(), args.as_ptr());
    }
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, item) in keywords {
        pairs.push(value::str_alloc(name.clone()));
        pairs.push(*item);
    }
    crate::builtins::call_kw(
        target,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    )
}

/// Origins whose aliases CPython rejects as class bases
/// (`Cannot subclass typing.Final[int]`). `Literal` is included although it
/// is not a `_SpecialForm` origin; `Protocol`/`IO` are valid bases.
fn alias_origin_rejects_subclass(name: &str) -> bool {
    matches!(
        name,
        "Final"
            | "ClassVar"
            | "Required"
            | "NotRequired"
            | "ReadOnly"
            | "Unpack"
            | "Concatenate"
            | "TypeGuard"
            | "TypeIs"
            | "TypeForm"
            | "Literal"
    )
}

/// `_GenericAlias.__mro_entries__(bases)`: CPython's PEP 560 hook.
///
/// A typing spelling (`typing.List[int]`) adds `Generic` after its origin;
/// a `types.GenericAlias`-shaped one (`list[int]`, `C[int]`) reports the
/// origin alone, and `Annotated[t, ...]` behaves like its underlying type.
extern "C" fn alias_mro_entries_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the original bases tuple.
    let alias = unsafe { *argv };
    let bases = unsafe { *argv.add(1) };
    alias_mro_entries(alias, bases)
}

fn alias_mro_entries(alias: i64, bases: i64) -> i64 {
    let origin = value::instance_attr(alias, "__origin__").unwrap_or(NONE);
    if origin == NONE {
        return value::tuple_new(Vec::new());
    }
    if let Some(origin_name) = value::class_display_name(origin) {
        if CLASSES.contains(&origin_name)
            && placeholder_class(origin_name) == origin
            && alias_origin_rejects_subclass(origin_name)
        {
            return type_error(&format!("Cannot subclass {}", value::repr(alias)));
        }
    }
    let origin = value::normalize_class_base(origin);
    let name = alias_display_name(alias);
    let base_items: Vec<i64> = value::as_tuple(bases)
        .map(|items| items.to_vec())
        .or_else(|| value::as_list(bases).map(|items| items.to_vec()))
        .unwrap_or_default();
    let roots = heap::root_values(&[origin, alias]);
    // `Generic[T]` itself is `_GenericAlias.__mro_entries__`'s special case:
    // it contributes `Generic` only when it is the last generic base. When a
    // later base is another generic alias (or `Protocol` is present), the
    // later base supplies `Generic` and this alias contributes nothing, so
    // `class C(Generic[T], MutableMapping[str, T])` resolves to
    // `(MutableMapping, Generic)` instead of a duplicate `Generic`.
    if origin == placeholder_class("Generic") {
        let position = base_items
            .iter()
            .position(|&existing| existing == alias)
            .unwrap_or(usize::MAX);
        let later_alias = base_items
            .iter()
            .skip(position.saturating_add(1))
            .any(|&existing| {
                existing != alias
                    && value::instance_class_value(existing) == Some(cached_class("_GenericAlias"))
            });
        let has_protocol = base_items
            .iter()
            .any(|&existing| existing == placeholder_class("Protocol"));
        let items = if later_alias || has_protocol {
            Vec::new()
        } else {
            vec![origin]
        };
        let roots_item = heap::root_values(&items);
        let result = value::tuple_new(items);
        heap::release_roots(roots_item);
        heap::release_roots(roots);
        return result;
    }
    let mut items: Vec<i64> = Vec::with_capacity(2);
    if !base_items
        .iter()
        .any(|&existing| container::equals(existing, origin))
    {
        items.push(origin);
    }
    // CPython's `_BaseGenericAlias.__mro_entries__` appends `Generic` for a
    // typing spelling unless a later base already supplies a subclass (or
    // another alias, which is presumed to).
    let add_generic = name.is_some()
        && !matches!(name, Some("Annotated" | "Generic" | "Protocol" | "IO"));
    if add_generic {
        let generic = placeholder_class("Generic");
        let position = base_items
            .iter()
            .position(|&existing| existing == alias)
            .unwrap_or(usize::MAX);
        let later_supplies = base_items
            .iter()
            .skip(position.saturating_add(1))
            .any(|&existing| {
                value::instance_class_value(existing) == Some(cached_class("_GenericAlias"))
                    || (value::as_class(existing).is_some() && typing_generic_base(existing))
            });
        if !later_supplies {
            items.push(generic);
        }
    }
    let roots_item = heap::root_values(&items);
    let result = value::tuple_new(items);
    heap::release_roots(roots_item);
    heap::release_roots(roots);
    result
}

/// Body of `_GenericAlias.__repr__`/`__str__`: `argv[0]` is the alias.
extern "C" fn generic_alias_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes `self` first (declared signature).
    let instance = unsafe { *argv };
    value::str_alloc(generic_alias_text(instance, 0))
}

/// The typing spelling recorded on an alias (`List` for `typing.List[int]`),
/// or `None` for a `types.GenericAlias`-shaped alias over a builtin.
fn alias_display_name(instance: i64) -> Option<&'static str> {
    value::instance_attr(instance, "_name").and_then(value::as_str)
}

/// `_GenericAlias.__eq__`: aliases compare by class, typing name, origin and
/// argument tuple. A typing alias (`typing.List[int]`) never equals a builtin
/// alias (`list[int]`), matching CPython.
extern "C" fn alias_eq_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then `other`.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    value::bool_value(alias_equals(left, right))
}

/// `_GenericAlias.__ne__`.
extern "C" fn alias_ne_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then `other`.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    value::bool_value(!alias_equals(left, right))
}

fn alias_equals(left: i64, right: i64) -> bool {
    let generic = cached_class("_GenericAlias");
    if value::instance_class_value(left) != Some(generic)
        || value::instance_class_value(right) != Some(generic)
    {
        return left == right;
    }
    if alias_display_name(left) != alias_display_name(right) {
        return false;
    }
    let Some(left_origin) = value::instance_attr(left, "__origin__") else {
        return false;
    };
    let Some(right_origin) = value::instance_attr(right, "__origin__") else {
        return false;
    };
    if !container::equals(left_origin, right_origin) {
        return false;
    }
    match (
        value::instance_attr(left, "__args__"),
        value::instance_attr(right, "__args__"),
    ) {
        (Some(left_args), Some(right_args)) => container::equals(left_args, right_args),
        (None, None) => true,
        _ => false,
    }
}

/// `_GenericAlias.__getitem__`: substitutes the alias's remaining type
/// parameters. An alias with no parameters is fully specialized and rejects
/// the subscription, like CPython (`SimpleMapping[str, Any][str]`).
extern "C" fn alias_getitem_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the index operand.
    let alias = unsafe { *argv };
    let index = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[alias, index]);
    let result = alias_getitem(alias, index);
    heap::release_roots(roots);
    result
}

fn alias_getitem(alias: i64, index: i64) -> i64 {
    let Some(params) = value::instance_attr(alias, "__parameters__").and_then(value::as_tuple)
    else {
        return type_error("There are no type variables left in the alias");
    };
    let params = params.to_vec();
    if params.is_empty() {
        return type_error(&format!(
            "There are no type variables left in {}",
            generic_alias_text(alias, 0)
        ));
    }
    let items = subscript_args(index);
    if items.len() != params.len() {
        return type_error(&format!(
            "Too many arguments for {}; actual {} expected {}",
            generic_alias_text(alias, 0),
            items.len(),
            params.len()
        ));
    }
    for item in &items {
        if !is_valid_substitution(*item) {
            return type_error(&format!(
                "Subscripted generics cannot be used with class and instance checks: {}",
                value::repr(*item)
            ));
        }
    }
    let Some(args) = value::instance_attr(alias, "__args__").and_then(value::as_tuple) else {
        return type_error("There are no type variables left in the alias");
    };
    let args = args.to_vec();
    let mapping: Vec<(i64, i64)> = params.into_iter().zip(items).collect();
    let roots = heap::root_values(&[alias]);
    let mut substituted = Vec::with_capacity(args.len());
    for item in &args {
        substituted.push(substitute_type(*item, &mapping, 0));
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    let origin = value::instance_attr(alias, "__origin__").unwrap_or(NONE);
    let name = alias_display_name(alias);
    let result = generic_alias_build(origin, substituted, name);
    heap::release_roots(roots);
    result
}

/// `alias | other`: build a union; `types::union_new` also accepts aliases.
extern "C" fn alias_or_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[left, right]);
    let union = crate::modules::types::union_new(&[left, right]);
    heap::release_roots(roots);
    union
}

/// `other | alias`: the reflected union keeps the operand order.
extern "C" fn alias_ror_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[left, right]);
    let union = crate::modules::types::union_new(&[right, left]);
    heap::release_roots(roots);
    union
}

/// `_GenericAlias.copy_with(params)`: the same origin and typing spelling with
/// the supplied argument list.
extern "C" fn alias_copy_with_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the parameter operand.
    let alias = unsafe { *argv };
    let parameters = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[alias, parameters]);
    let result = alias_copy_with(alias, parameters);
    heap::release_roots(roots);
    result
}

fn alias_copy_with(alias: i64, parameters: i64) -> i64 {
    let items = if let Some(items) = value::as_tuple(parameters) {
        items.to_vec()
    } else if let Some(items) = value::as_list(parameters) {
        items.to_vec()
    } else {
        subscript_args(parameters)
    };
    let origin = value::instance_attr(alias, "__origin__").unwrap_or(NONE);
    generic_alias_build(origin, items, alias_display_name(alias))
}

/// Whether `arg` may replace a type parameter. CPython's
/// `__typing_subst__` rejects tuples, the special forms (`Generic`,
/// `Protocol`, `Final`, `ClassVar`, `Optional`) and their aliases.
fn is_valid_substitution(arg: i64) -> bool {
    if value::as_tuple(arg).is_some() {
        return false;
    }
    if let Some(name) = value::class_display_name(arg) {
        if CLASSES.contains(&name)
            && value::as_class(arg).is_some()
            && placeholder_class(name) == arg
            && matches!(
                name,
                "Optional" | "Generic" | "Protocol" | "Final" | "ClassVar" | "Union"
            )
        {
            return false;
        }
    }
    if let Some(origin) = value::instance_attr(arg, "__origin__") {
        if let Some(name) = value::class_display_name(origin) {
            if CLASSES.contains(&name)
                && placeholder_class(name) == origin
                && matches!(
                    name,
                    "Optional" | "Generic" | "Protocol" | "Final" | "ClassVar"
                )
            {
                return false;
            }
        }
    }
    value::as_class(arg).is_some()
        || value::as_function(arg).is_some()
        || arg == NONE
        || value::as_str(arg).is_some()
        || crate::modules::types::is_union(arg)
        || value::instance_class_value(arg) == Some(cached_class("_GenericAlias"))
        || is_type_alias_value(arg)
        || is_union_member_value(arg)
        || value::instance_class_value(arg) == Some(typevar_class())
        || value::instance_class_value(arg) == Some(typevar_like_class("ParamSpec"))
        || value::instance_class_value(arg) == Some(typevar_like_class("TypeVarTuple"))
        || value::instance_class_value(arg) == Some(forward_ref_class())
}

/// Replaces the parameter occurrences in one alias argument, rebuilding
/// nested aliases, unions and annotation metadata.
fn substitute_type(v: i64, mapping: &[(i64, i64)], depth: usize) -> i64 {
    if depth > 32 {
        return v;
    }
    if let Some((_, replacement)) = mapping.iter().find(|(key, _)| *key == v) {
        return *replacement;
    }
    if value::instance_class_value(v) == Some(cached_class("_GenericAlias")) {
        let origin = value::instance_attr(v, "__origin__").unwrap_or(NONE);
        let roots = heap::root_values(&[v, origin]);
        if let Some(metadata) = annotated_metadata(v) {
            let new_origin = substitute_type(origin, mapping, depth + 1);
            let mut items = Vec::with_capacity(metadata.len() + 1);
            items.push(new_origin);
            for item in metadata {
                items.push(substitute_type(*item, mapping, depth + 1));
            }
            let item_roots = heap::root_values(&items);
            let result = annotated_alias(value::tuple_new(items));
            heap::release_roots(item_roots);
            heap::release_roots(roots);
            return result;
        }
        let Some(args) = value::instance_attr(v, "__args__").and_then(value::as_tuple) else {
            heap::release_roots(roots);
            return v;
        };
        let args = args.to_vec();
        let mut new_args = Vec::with_capacity(args.len());
        for item in &args {
            new_args.push(substitute_type(*item, mapping, depth + 1));
            if exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
        }
        let arg_roots = heap::root_values(&new_args);
        let result = generic_alias_build(origin, new_args, alias_display_name(v));
        heap::release_roots(arg_roots);
        heap::release_roots(roots);
        return result;
    }
    if crate::modules::types::is_union(v) {
        let Some(args) = value::instance_attr(v, "__args__").and_then(value::as_tuple) else {
            return v;
        };
        let args = args.to_vec();
        let roots = heap::root_values(&[v]);
        let mut new_args = Vec::with_capacity(args.len());
        for item in &args {
            new_args.push(substitute_type(*item, mapping, depth + 1));
            if exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
        }
        let arg_roots = heap::root_values(&new_args);
        let result = crate::modules::types::union_new(&new_args);
        heap::release_roots(arg_roots);
        heap::release_roots(roots);
        return result;
    }
    v
}

/// Nesting rendered by [`generic_alias_text`] before the remaining arguments
/// are elided as `...`; guards against pathological alias graphs.
const MAX_ALIAS_REPR_DEPTH: usize = 16;

/// The metadata tuple of an `Annotated[...]` alias, or `None`.
///
/// Only Hydro's `_GenericAlias` carries `__metadata__`, so a user object with
/// a same-named attribute is not mistaken for an annotated alias.
fn annotated_metadata(v: i64) -> Option<&'static [i64]> {
    let metadata = value::instance_attr(v, "__metadata__")?;
    if value::instance_class_value(v)? != cached_class("_GenericAlias") {
        return None;
    }
    value::as_tuple(metadata)
}

/// Renders an alias as `origin[arg, ...]`, or just `origin` without
/// arguments.
fn generic_alias_text(instance: i64, depth: usize) -> String {
    let unpacked = value::instance_attr(instance, "__unpacked__").is_some_and(value::truthy);
    let decorate = |rendered: String| -> String {
        if !unpacked {
            return rendered;
        }
        if alias_display_name(instance).is_some() {
            format!("typing.Unpack[{rendered}]")
        } else {
            format!("*{rendered}")
        }
    };
    // An `Annotated[...]` alias stores the annotated type in `__origin__`,
    // so its repr puts the origin back inside the brackets followed by the
    // metadata values.
    if let Some(metadata) = annotated_metadata(instance) {
        let origin = value::instance_attr(instance, "__origin__").unwrap_or(NONE);
        let mut rendered = String::from("typing.Annotated[");
        rendered.push_str(&alias_arg_text(origin, depth + 1));
        for item in metadata {
            rendered.push_str(", ");
            rendered.push_str(&value::repr(*item));
        }
        rendered.push(']');
        return rendered;
    }
    let origin = value::instance_attr(instance, "__origin__").unwrap_or(NONE);
    // A typing alias records its spelling (`typing.List[int]`), while a
    // `types.GenericAlias`-shaped alias renders through its origin
    // (`list[int]`).
    let origin_text = match alias_display_name(instance) {
        Some(name) => format!("typing.{name}"),
        None => alias_origin_text(origin),
    };
    let Some(args) = value::instance_attr(instance, "__args__").and_then(value::as_tuple) else {
        return decorate(origin_text);
    };
    if args.is_empty() {
        // `typing.Tuple[()]` is the one empty-argument alias CPython spells
        // with an explicit empty tuple.
        if alias_display_name(instance) == Some("Tuple") {
            return decorate(format!("{origin_text}[()]"));
        }
        return decorate(origin_text);
    }
    let mut rendered = String::with_capacity(origin_text.len() + 2);
    rendered.push_str(&origin_text);
    rendered.push('[');
    for (position, arg) in args.iter().enumerate() {
        if position > 0 {
            rendered.push_str(", ");
        }
        rendered.push_str(&alias_arg_text(*arg, depth + 1));
    }
    rendered.push(']');
    decorate(rendered)
}

/// Name of an alias origin: a class or builtin name, otherwise the origin's
/// own `repr` (a PEP 695 alias renders as its name).
fn alias_origin_text(origin: i64) -> String {
    // A user class renders its module-qualified name (`__main__.Box[int]`),
    // exactly like `type.__repr__`; builtin origins stay bare (`list[int]`).
    if value::as_class(origin).is_some() {
        return value::class_repr_name(origin);
    }
    if let Some(function) = value::as_function(origin) {
        return function.name.clone();
    }
    value::repr(origin)
}

/// One alias argument, spelled the way CPython's `types.GenericAlias` repr
/// does: type values by name (`int`, not `<class 'int'>`), nested aliases
/// recursively, `...` for the variadic parameter, and `repr` otherwise.
fn alias_arg_text(arg: i64, depth: usize) -> String {
    if depth > MAX_ALIAS_REPR_DEPTH {
        return "...".to_string();
    }
    if value::instance_class_value(arg) == Some(cached_class("_GenericAlias")) {
        return generic_alias_text(arg, depth);
    }
    if crate::modules::types::is_union(arg) {
        return value::repr(arg);
    }
    // `Callable[[int], str]` stores its parameter list as a list argument;
    // render the element types rather than their underlying function values.
    if let Some(items) = value::as_list(arg) {
        let rendered: Vec<String> = items
            .iter()
            .map(|item| alias_arg_text(*item, depth + 1))
            .collect();
        return format!("[{}]", rendered.join(", "));
    }
    if let Some(name) = value::class_display_name(arg) {
        // A bare typing alias used as an argument keeps its module spelling
        // (`typing.Final`, `typing.List`), like CPython.
        if value::as_class(arg).is_some()
            && CLASSES.contains(&name)
            && placeholder_class(name) == arg
        {
            return format!("typing.{name}");
        }
        return name.to_string();
    }
    if let Some(function) = value::as_function(arg) {
        return function.name.clone();
    }
    // Hydro materialises the `...` literal as `None` (see
    // `Const::Ellipsis`), so the variadic parameter arrives as `None`; it is
    // the only `None` a type argument carries in practice, and CPython spells
    // that slot `...`.
    if arg == NONE {
        return "...".to_string();
    }
    value::repr(arg)
}

/// `typing._ConcatenateGenericAlias`: a real alias value, not an inert
/// placeholder.
///
/// CPython's class inherits `_GenericAlias`, whose constructor records the
/// origin and the argument tuple. Some `typing_extensions` releases also pass
/// `_typevar_types=(...)` and `_paramspec_tvars=True` as keyword-only
/// arguments; the runtime accepts and stores them so such construction
/// succeeds instead of raising `TypeError`. `__parameters__` is derived from
/// the arguments through the same collector used by
/// `_collect_type_vars`.
fn concatenate_generic_alias_class() -> i64 {
    let signature = vec![
        value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "origin".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "args".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        },
    ];
    let init = value::native_function_new("typing", "_concatenate_generic_alias_init", usize::MAX);
    value::function_set_signature(init, signature);
    value::function_set_full_entry(
        init,
        concatenate_generic_alias_init_entry as *const () as usize,
    );
    value::class_new(
        "_ConcatenateGenericAlias".to_string(),
        NONE,
        vec![("__init__".to_string(), init)],
    )
}

/// Constructor body for [`concatenate_generic_alias_class`].
extern "C" fn concatenate_generic_alias_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes `self`, `origin`, `args`, then the
    // `**kwargs` dict in signature order.
    let instance = unsafe { *argv };
    let origin = unsafe { *argv.add(1) };
    let args = unsafe { *argv.add(2) };
    let kwargs = unsafe { *argv.add(3) };
    let args_tuple = if let Some(items) = value::as_tuple(args) {
        value::tuple_new(items.to_vec())
    } else if let Some(items) = value::as_list(args) {
        value::tuple_new(items.to_vec())
    } else {
        value::tuple_new(vec![args])
    };
    let mut typevar_types = NONE;
    let mut paramspec_tvars = FALSE;
    if let Some(pairs) = value::as_dict(kwargs) {
        for (key, item) in pairs {
            let Some(keyword) = value::as_str(*key) else {
                return type_error("keyword names must be str");
            };
            match keyword {
                "_typevar_types" => typevar_types = *item,
                "_paramspec_tvars" => {
                    paramspec_tvars = value::bool_value(value::truthy(*item));
                }
                other => {
                    return type_error(&format!(
                        "_ConcatenateGenericAlias() got an unexpected keyword argument '{other}'"
                    ))
                }
            }
        }
    }
    let roots = heap::root_values(&[origin, args_tuple, typevar_types]);
    let parameters = collect_type_vars(args_tuple);
    let parameter_roots = heap::root_values(&[parameters]);
    value::instance_setattr(instance, "__origin__".to_string(), origin);
    value::instance_setattr(instance, "__args__".to_string(), args_tuple);
    value::instance_setattr(instance, "_typevar_types".to_string(), typevar_types);
    value::instance_setattr(instance, "_paramspec_tvars".to_string(), paramspec_tvars);
    value::instance_setattr(instance, "__parameters__".to_string(), parameters);
    heap::release_roots(parameter_roots);
    heap::release_roots(roots);
    NONE
}

/// Module-call form of `typing._ConcatenateGenericAlias(origin, args, *,
/// _typevar_types, _paramspec_tvars)`.
///
/// `typing_extensions` reaches the class through the module (`typing._ConcatenateGenericAlias`)
/// and through its local alias, so the keyword-bearing call must work when it
/// lowers as a module call as well. The native class call path binds the
/// arguments, so both spellings share one validation: the `__init__` body
/// above accepts the two keyword-only metadata names and rejects everything
/// else with CPython's `TypeError`.
fn concatenate_generic_alias_new(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let class = cached_class("_ConcatenateGenericAlias");
    let class_roots = heap::root_values(&[class]);
    // Keyword names are freshly allocated strings; root each one before the
    // next allocation can trigger a collection.
    let mut words: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    let mut name_roots: Vec<usize> = Vec::with_capacity(keywords.len());
    for (name, keyword) in keywords {
        let key = value::str_alloc(name.clone());
        name_roots.push(heap::root_values(&[key]));
        words.push(key);
        words.push(*keyword);
    }
    let result = crate::builtins::call_kw(
        class,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        words.as_ptr(),
    );
    for start in name_roots.into_iter().rev() {
        heap::release_roots(start);
    }
    heap::release_roots(class_roots);
    result
}

/// `typing.overload(func)`: records an overload stub and returns the callable.
///
/// CPython replaces the decorated function with an `_overload_dummy`
/// placeholder; Hydro returns the function itself so a direct call still
/// works, while the registry (the observable state) matches CPython's.
fn overload(func: i64) -> i64 {
    if value::as_function(func).is_some() {
        let key = overload_key(func);
        // The registry is Rust-side memory the collector cannot scan; keep the
        // stub alive exactly like a module global.
        heap::add_thread_root(func);
        overload_registry()
            .entries
            .entry(key)
            .or_default()
            .push(func);
    }
    func
}

/// `typing.get_overloads(func)`: the stubs registered for `func`'s name.
fn get_overloads(func: i64) -> i64 {
    if value::as_function(func).is_none() {
        return exc::raise_with_message(TYPE_ERROR, "get_overloads() argument must be a function");
    }
    let key = overload_key(func);
    let entries = {
        let registry = overload_registry();
        registry.entries.get(&key).cloned().unwrap_or_default()
    };
    value::list_new(entries)
}

/// `typing.clear_overloads()`: forgets every registered stub.
///
/// The stubs' conservative roots stay installed (the globals store keeps
/// replaced values rooted too), so this can never free a function a compiled
/// module still names.
fn clear_overloads() -> i64 {
    overload_registry().entries.clear();
    NONE
}

/// `typing.disjoint_base(cls)` (PEP 800): a marker decorator.
///
/// CPython 3.15 records a flag on the class so the compiler can reject
/// incompatible diamond inheritance; Hydro has no such compiler flag, and the
/// decorator returns the class unchanged, as both CPython's implementation and
/// `typing_extensions`' fallback do.
fn disjoint_base(cls: i64) -> i64 {
    if value::as_class(cls).is_none() {
        return type_error("disjoint_base() argument must be a class");
    }
    cls
}

/// `typing.NoDefault` / `typing.NoExtraItems`: the CPython 3.13+ singleton
/// sentinels. Each is an instance of a cached `*Type` class whose `__repr__`
/// is the module-qualified spelling, so identity comparisons and the
/// introspection pydantic/typing_extensions perform agree with CPython.
fn sentinel(which: &str) -> i64 {
    let key = format!("typing.{which}");
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return cached;
    }
    let class_key = format!("typing.{which}Type");
    let class = match crate::core::globals::registry_get(&class_key) {
        Some(class) => class,
        None => {
            let (function_name, entry): (&'static str, extern "C" fn(*const i64) -> i64) =
                match which {
                    "NoDefault" => ("_no_default_repr", no_default_repr_entry),
                    _ => ("_no_extra_items_repr", no_extra_items_repr_entry),
                };
            let repr = value::native_function_new("typing", function_name, 1);
            value::function_set_signature(
                repr,
                vec![value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                }],
            );
            value::function_set_full_entry(repr, entry as *const () as usize);
            let roots = heap::root_values(&[repr]);
            let class = value::class_new(
                format!("{which}Type"),
                NONE,
                vec![("__repr__".to_string(), repr)],
            );
            let class_roots = heap::root_values(&[class]);
            crate::core::globals::registry_set(&class_key, class);
            heap::release_roots(class_roots);
            heap::release_roots(roots);
            class
        }
    };
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    crate::core::globals::registry_set(&key, instance);
    heap::release_roots(roots);
    instance
}

extern "C" fn no_default_repr_entry(_argv: *const i64) -> i64 {
    value::str_alloc("typing.NoDefault".to_string())
}

extern "C" fn no_extra_items_repr_entry(_argv: *const i64) -> i64 {
    value::str_alloc("typing.NoExtraItems".to_string())
}


/// Generation-tagged cache for the TypedDict machinery (the metaclass, its
/// internal base and the functional factory).
///
/// The values are process-wide GC roots, so a stale entry from a previous
/// heap generation must never be handed out after [`heap::reset`].
fn cached_typing_value(key: &str, create: impl FnOnce() -> i64) -> i64 {
    let generation_key = format!("{key}.generation");
    let generation =
        value::encode_int(i64::try_from(heap::generation()).unwrap_or(i64::MAX)).unwrap_or(NONE);
    if crate::core::globals::registry_get(&generation_key) == Some(generation) {
        if let Some(cached) = crate::core::globals::registry_get(key) {
            return cached;
        }
    }
    let created = create();
    if exc::pending() || created == NONE {
        return created;
    }
    let roots = heap::root_values(&[created]);
    crate::core::globals::registry_set(key, created);
    crate::core::globals::registry_set(&generation_key, generation);
    heap::release_roots(roots);
    created
}

/// One positional parameter of a native signature.
fn positional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

/// Whether `class` is an instance of the native `_TypedDictMeta`.
///
/// The display name is checked instead of allocating the metaclass: the hot
/// path (`builtins` asks whether a called class is a TypedDict) must not
/// import `typing` on its own.
fn is_typed_dict_metaclass(class: i64) -> bool {
    class != NONE && value::class_display_name(class) == Some("_TypedDictMeta")
}

/// `typing._TypedDictMeta`: the metaclass of every TypedDict class.
///
/// CPython's `_TypedDictMeta.__new__` receives the class header keywords
/// (`total=False`), validates the bases, replaces them with `(dict,)` (or
/// `(Generic, dict)`) and publishes the runtime field metadata. The native
/// trampoline forwards to [`typed_dict_create`].
fn typed_dict_metaclass() -> i64 {
    cached_typing_value("typing._TypedDictMeta.class", || {
        let new = value::function_new(
            typed_dict_new_entry as *const () as usize,
            usize::MAX,
            "_TypedDictMeta.__new__".to_string(),
        );
        value::function_set_signature(
            new,
            vec![
                positional_parameter("cls"),
                positional_parameter("name"),
                positional_parameter("bases"),
                positional_parameter("namespace"),
                value::ParamMeta {
                    name: "total".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(TRUE),
                },
            ],
        );
        value::function_set_full_entry(new, typed_dict_new_entry as *const () as usize);
        let roots = heap::root_values(&[new]);
        let class = value::class_new_multi(
            "_TypedDictMeta".to_string(),
            vec![value::native_type_class()],
            NONE,
            vec![(
                "__new__".to_string(),
                new,
                hydro_ir::MethodKind::Staticmethod,
            )],
            Vec::new(),
        );
        heap::release_roots(roots);
        class
    })
}

/// `typing._TypedDict`: the internal base `TypedDict.__mro_entries__`
/// expands to. It exists only to make every TypedDict class an instance of
/// `_TypedDictMeta`; the real bases are installed by the metaclass.
fn typed_dict_base() -> i64 {
    cached_typing_value("typing._TypedDict.class", || {
        let meta = typed_dict_metaclass();
        if exc::pending() {
            return NONE;
        }
        let roots = heap::root_values(&[meta]);
        let class = value::class_new_multi_without_hooks(
            "TypedDict".to_string(),
            Vec::new(),
            meta,
            Vec::new(),
            Vec::new(),
        );
        heap::release_roots(roots);
        class
    })
}

/// `typing.TypedDict`: the functional-syntax factory, a function value like
/// CPython's. It is not a class, so `is_typeddict(TypedDict)` is false; class
/// statements reach the metaclass through `TypedDict.__mro_entries__`.
fn typed_dict_factory() -> i64 {
    cached_typing_value("typing.TypedDict.factory", || {
        let factory = value::function_new(
            typed_dict_factory_entry as *const () as usize,
            usize::MAX,
            "TypedDict".to_string(),
        );
        value::function_set_signature(
            factory,
            vec![
                value::ParamMeta {
                    name: "typename".to_string(),
                    kind: ParamKind::PosOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "fields".to_string(),
                    kind: ParamKind::PosOnly,
                    default: Some(NONE),
                },
                value::ParamMeta {
                    name: "total".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(TRUE),
                },
            ],
        );
        value::function_set_full_entry(factory, typed_dict_factory_entry as *const () as usize);
        let roots = heap::root_values(&[factory]);
        let module = value::str_alloc("typing".to_string());
        let name = value::str_alloc("TypedDict".to_string());
        let root = heap::root_values(&[module, name]);
        value::function_setattr(factory, "__module__", module);
        value::function_setattr(factory, "__name__", name);
        value::function_setattr(factory, "__qualname__", name);
        heap::release_roots(root);
        let mro_entries = value::function_new(
            typed_dict_mro_entries_entry as *const () as usize,
            usize::MAX,
            "__mro_entries__".to_string(),
        );
        value::function_set_signature(mro_entries, vec![positional_parameter("bases")]);
        value::function_set_full_entry(
            mro_entries,
            typed_dict_mro_entries_entry as *const () as usize,
        );
        let mro_roots = heap::root_values(&[mro_entries]);
        value::function_setattr(factory, "__mro_entries__", mro_entries);
        heap::release_roots(mro_roots);
        heap::release_roots(roots);
        factory
    })
}

/// Whether `class` is the native `typing.NamedTuple` placeholder.
///
/// The class syntax (`class Point(NamedTuple):`) uses the placeholder as its
/// base, while the functional syntax (`NamedTuple("Url", [...])`) calls the
/// same value. [`crate::core::builtins::instantiate`] routes that call to
/// [`named_tuple_construct`]; the identity check keeps an unrelated user class
/// that happens to be named `NamedTuple` out of the rewrite.
pub(crate) fn is_namedtuple_placeholder_class(class: i64) -> bool {
    value::class_display_name(class) == Some("NamedTuple")
        && placeholder_class("NamedTuple") == class
}

/// Functional `typing.NamedTuple(typename, fields, /, **kwargs)`.
///
/// CPython builds the result with `collections.namedtuple` and adds the
/// annotation mapping and `typing` provenance. `fields` is an iterable of
/// `(name, type)` pairs (a bare name is accepted with an `Any` annotation) and
/// `kwargs` is the deprecated `name=type` alternative.
pub(crate) fn named_tuple_construct(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(typename) = args.first().copied() else {
        return type_error("NamedTuple() missing required argument 'typename' (pos 1)");
    };
    let Some(_typename_text) = value::as_str(typename) else {
        return type_error(&format!(
            "NamedTuple() argument 1 must be str, not {}",
            value::type_name(typename)
        ));
    };
    let fields = args.get(1).copied().unwrap_or(NONE);
    let any = constant("Any");
    let mut names: Vec<i64> = Vec::new();
    let mut annotations: Vec<(i64, i64)> = Vec::new();
    if fields != NONE {
        let items: Vec<i64> = if let Some(items) = value::as_list(fields) {
            items.to_vec()
        } else if let Some(items) = value::as_tuple(fields) {
            items.to_vec()
        } else {
            return type_error(&format!(
                "NamedTuple() argument 2 must be an iterable, not {}",
                value::type_name(fields)
            ));
        };
        for item in items {
            if value::as_str(item).is_some() {
                // A bare name carries no annotation; CPython's functional
                // syntax normally uses pairs, but the tolerant form is
                // harmless and keeps `NamedTuple('T', ['a', 'b'])` working.
                names.push(item);
                annotations.push((item, any));
                continue;
            }
            let pair: Option<(i64, i64)> = if let Some(pair) = value::as_list(item) {
                (pair.len() == 2).then(|| (pair[0], pair[1]))
            } else if let Some(pair) = value::as_tuple(item) {
                (pair.len() == 2).then(|| (pair[0], pair[1]))
            } else {
                None
            };
            let Some((field, annotation)) = pair else {
                return type_error(&format!(
                    "NamedTuple() field must be a (name, type) pair, not {}",
                    value::type_name(item)
                ));
            };
            if value::as_str(field).is_none() {
                return type_error(&format!(
                    "NamedTuple() field name must be str, not {}",
                    value::type_name(field)
                ));
            }
            names.push(field);
            annotations.push((field, annotation));
        }
    } else if !keywords.is_empty() {
        for (field, annotation) in keywords {
            let field = value::str_alloc(field.clone());
            names.push(field);
            annotations.push((field, *annotation));
        }
    }
    // The name and annotation values are owned by the caller's argument list
    // or freshly allocated above; root them and the class while the namedtuple
    // machinery allocates.
    let mark = heap::root_values(&names);
    let annotation_values: Vec<i64> = annotations
        .iter()
        .flat_map(|(field, annotation)| [*field, *annotation])
        .collect();
    let annotation_roots = heap::root_values(&annotation_values);
    let names_list = value::list_new(names);
    if exc::pending() {
        heap::release_roots(annotation_roots);
        heap::release_roots(mark);
        return NONE;
    }
    let list_roots = heap::root_values(&[names_list]);
    let class = crate::modules::collections::call("namedtuple", &[typename, names_list]);
    if exc::pending() {
        heap::release_roots(list_roots);
        heap::release_roots(annotation_roots);
        heap::release_roots(mark);
        return class;
    }
    let class_roots = heap::root_values(&[class]);
    let annotations = value::dict_new(annotations);
    let module = crate::exc::frame_module_at(0)
        .map(value::str_alloc)
        .unwrap_or_else(|| value::str_alloc("typing".to_string()));
    let factory = constant("NamedTuple");
    let orig_bases = value::tuple_new(vec![factory]);
    let extra_roots = heap::root_values(&[annotations, module, factory, orig_bases]);
    value::class_set_attr(class, "__annotations__".to_string(), annotations);
    value::class_set_attr(class, "__module__".to_string(), module);
    value::class_set_attr(class, "__orig_bases__".to_string(), orig_bases);
    heap::release_roots(extra_roots);
    heap::release_roots(class_roots);
    heap::release_roots(list_roots);
    heap::release_roots(annotation_roots);
    heap::release_roots(mark);
    class
}

/// `TypedDict.__mro_entries__(bases)`: always expands to the internal
/// `_TypedDict` class, existing or new.
extern "C" fn typed_dict_mro_entries_entry(_argv: *const i64) -> i64 {
    let base = typed_dict_base();
    if exc::pending() {
        return NONE;
    }
    let roots = heap::root_values(&[base]);
    let tuple = value::tuple_new(vec![base]);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    tuple
}


/// Entry point of `_TypedDictMeta.__new__(cls, name, bases, namespace,
/// total=True)`. The full signature starts with the metaclass receiver.
extern "C" fn typed_dict_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder supplies one slot per declared parameter.
    let (name, bases, namespace, total) =
        unsafe { (*argv.add(1), *argv.add(2), *argv.add(3), *argv.add(4)) };
    typed_dict_create(name, bases, namespace, total)
}

/// Entry point of the functional `TypedDict(typename, fields=..., *,
/// total=True)` factory.
extern "C" fn typed_dict_factory_entry(argv: *const i64) -> i64 {
    // SAFETY: the binder supplies one slot per declared parameter.
    let (typename, fields, total) = unsafe { (*argv, *argv.add(1), *argv.add(2)) };
    let Some(name) = value::as_str(typename) else {
        return type_error(&format!(
            "type.__new__() argument 1 must be str, not {}",
            value::type_name(typename)
        ));
    };
    let fields = if fields == NONE {
        // CPython 3.14 deprecates omitting the field mapping; an empty
        // TypedDict is still created so the call remains observable.
        value::dict_new(Vec::new())
    } else {
        crate::builtins::dict_from(fields)
    };
    if exc::pending() {
        return NONE;
    }
    let factory = constant("TypedDict");
    let module = crate::exc::frame_module_at(0)
        .map(value::str_alloc)
        .unwrap_or_else(|| value::str_alloc("typing".to_string()));
    let annotations = value::str_alloc("__annotations__".to_string());
    let module_key = value::str_alloc("__module__".to_string());
    let orig_key = value::str_alloc("__orig_bases__".to_string());
    let roots = heap::root_values(&[fields, factory, module, annotations, module_key, orig_key]);
    let orig_bases = value::tuple_new(vec![factory]);
    let orig_roots = heap::root_values(&[orig_bases]);
    let namespace = value::dict_new(vec![
        (annotations, fields),
        (module_key, module),
        (orig_key, orig_bases),
    ]);
    heap::release_roots(orig_roots);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    let name_value = value::str_alloc(name.to_string());
    let bases_value = value::tuple_new(Vec::new());
    let roots = heap::root_values(&[namespace, name_value, bases_value]);
    let created = typed_dict_create(name_value, bases_value, namespace, total);
    heap::release_roots(roots);
    created
}

/// `typing._get_typeddict_qualifiers`: the `Required`/`NotRequired`/
/// `ReadOnly` wrappers around an annotation, unwrapping `Annotated` and the
/// qualifiers themselves.
fn typed_dict_qualifiers(annotation: i64) -> (Option<bool>, bool) {
    let required = placeholder_class("Required");
    let not_required = placeholder_class("NotRequired");
    let readonly = placeholder_class("ReadOnly");
    let annotated = placeholder_class("Annotated");
    let mut current = annotation;
    let mut is_required: Option<bool> = None;
    let mut is_readonly = false;
    for _ in 0..64 {
        let origin = alias_origin(current);
        if origin == annotated {
            let Some(first) = value::as_tuple(alias_args(current)).and_then(|args| args.first().copied()) else {
                break;
            };
            current = first;
            continue;
        }
        if origin == required || origin == not_required || origin == readonly {
            if origin == required {
                is_required = Some(true);
            } else if origin == not_required {
                is_required = Some(false);
            } else {
                is_readonly = true;
            }
            let Some(first) = value::as_tuple(alias_args(current)).and_then(|args| args.first().copied()) else {
                break;
            };
            current = first;
            continue;
        }
        break;
    }
    (is_required, is_readonly)
}

/// One class's own `__annotations__` mapping, without consulting bases.
fn typed_dict_own_annotations(class: i64) -> Option<i64> {
    match value::class_own_lookup(class, "__annotations__") {
        Some(value::ClassEntry::Attr(item)) if value::as_dict(item).is_some() => Some(item),
        _ => None,
    }
}

/// One class's own key-set attribute (`__required_keys__`, ...) as string keys.
fn typed_dict_own_keys(class: i64, name: &str) -> Vec<i64> {
    let Some(value::ClassEntry::Attr(item)) = value::class_own_lookup(class, name) else {
        return Vec::new();
    };
    let keys = value::as_set(item)
        .or_else(|| value::as_frozenset(item))
        .map(|items| items.to_vec())
        .unwrap_or_default();
    keys.into_iter()
        .filter(|key| value::as_str(*key).is_some())
        .collect()
}

/// Appends or replaces one mapping entry, keeping the first insertion slot
/// (CPython's `dict.update` order).
fn upsert_pair(pairs: &mut Vec<(i64, i64)>, key: i64, item: i64) {
    if let Some(entry) = pairs
        .iter_mut()
        .find(|(existing, _)| container::equals(*existing, key))
    {
        entry.1 = item;
    } else {
        pairs.push((key, item));
    }
}

/// Shared implementation of the class-statement metaclass hook and the
/// functional syntax: validates the bases, rewrites them to `(dict,)` (or
/// `(Generic, dict)`), merges the field annotations and publishes
/// `__required_keys__`/`__optional_keys__`/`__readonly_keys__`/
/// `__mutable_keys__`/`__total__`.
fn typed_dict_create(name: i64, bases: i64, namespace: i64, total: i64) -> i64 {
    let Some(name_text) = value::as_str(name).map(str::to_string) else {
        return type_error(&format!(
            "type.__new__() argument 1 must be str, not {}",
            value::type_name(name)
        ));
    };
    let base_items: Vec<i64> = if let Some(items) = value::as_tuple(bases) {
        items.to_vec()
    } else if let Some(items) = value::as_list(bases) {
        items.to_vec()
    } else {
        return type_error(&format!(
            "type.__new__() argument 2 must be tuple, not {}",
            value::type_name(bases)
        ));
    };
    let Some(entries) = value::as_dict(namespace) else {
        return type_error(&format!(
            "type.__new__() argument 3 must be dict, not {}",
            value::type_name(namespace)
        ));
    };
    let entries = entries.to_vec();
    let generic = placeholder_class("Generic");
    let mut generic_base = false;
    for &base in &base_items {
        if base == generic {
            generic_base = true;
            continue;
        }
        let is_generic_class = value::as_class(base).is_some() && typing_generic_base(base);
        if is_generic_class {
            generic_base = true;
            continue;
        }
        if is_typed_dict_metaclass(value::class_metaclass(base)) {
            continue;
        }
        return type_error("cannot inherit from both a TypedDict type and a non-TypedDict base class");
    }
    let dict_class = value::dict_class();
    let mut new_bases = Vec::with_capacity(usize::from(generic_base) + 1);
    if generic_base {
        new_bases.push(generic);
    }
    new_bases.push(dict_class);

    // Root everything reachable only from native memory: the namespace and
    // the base classes own the annotation values, the merged mapping and the
    // fresh key sets are built here.
    let mut keep: Vec<i64> = Vec::with_capacity(base_items.len() + 4);
    keep.push(namespace);
    keep.extend(base_items.iter().copied());
    let roots = heap::root_values(&keep);

    // Merge the inherited annotations base-first, then the class's own.
    let mut annotations: Vec<(i64, i64)> = Vec::new();
    for &base in &base_items {
        if !is_typed_dict_metaclass(value::class_metaclass(base)) {
            continue;
        }
        if let Some(mapping) = typed_dict_own_annotations(base) {
            if let Some(pairs) = value::as_dict(mapping) {
                for (key, item) in pairs {
                    upsert_pair(&mut annotations, *key, *item);
                }
            }
        }
    }
    let own_annotations = entries
        .iter()
        .find(|(key, _)| value::as_str(*key) == Some("__annotations__"))
        .map(|(_, item)| *item)
        .and_then(|item| value::as_dict(item).map(|pairs| pairs.to_vec()))
        .unwrap_or_default();
    for (key, item) in &own_annotations {
        upsert_pair(&mut annotations, *key, *item);
    }

    // Inherited key sets, then this class's own fields qualified by `total`
    // (and the `Required`/`NotRequired`/`ReadOnly` wrappers).
    let mut required = Vec::new();
    let mut optional = Vec::new();
    let mut readonly = Vec::new();
    let mut mutable = Vec::new();
    for &base in &base_items {
        if !is_typed_dict_metaclass(value::class_metaclass(base)) {
            continue;
        }
        for key in typed_dict_own_keys(base, "__required_keys__") {
            if !required.contains(&key) {
                required.push(key);
            }
            optional.retain(|existing| *existing != key);
        }
        for key in typed_dict_own_keys(base, "__optional_keys__") {
            if !optional.contains(&key) {
                optional.push(key);
            }
            required.retain(|existing| *existing != key);
        }
        for key in typed_dict_own_keys(base, "__readonly_keys__") {
            if !readonly.contains(&key) {
                readonly.push(key);
            }
            mutable.retain(|existing| *existing != key);
        }
        for key in typed_dict_own_keys(base, "__mutable_keys__") {
            if !mutable.contains(&key) {
                mutable.push(key);
            }
            readonly.retain(|existing| *existing != key);
        }
    }
    let total_is_true = value::truthy(total);
    for (key, annotation) in &own_annotations {
        let (qualifier, is_readonly) = typed_dict_qualifiers(*annotation);
        let is_required = qualifier.unwrap_or(total_is_true);
        if is_required {
            if !required.contains(key) {
                required.push(*key);
            }
            optional.retain(|existing| *existing != *key);
        } else {
            if !optional.contains(key) {
                optional.push(*key);
            }
            required.retain(|existing| *existing != *key);
        }
        if is_readonly {
            if !readonly.contains(key) {
                readonly.push(*key);
            }
            mutable.retain(|existing| *existing != *key);
        } else {
            if !mutable.contains(key) {
                mutable.push(*key);
            }
            readonly.retain(|existing| *existing != *key);
        }
    }

    const RESERVED: [&str; 6] = [
        "__annotations__",
        "__required_keys__",
        "__optional_keys__",
        "__readonly_keys__",
        "__mutable_keys__",
        "__total__",
    ];
    let mut methods: Vec<(String, i64, hydro_ir::MethodKind)> = Vec::with_capacity(entries.len());
    let mut attrs: Vec<(String, i64)> = Vec::with_capacity(entries.len() + 6);
    let mut has_orig_bases = false;
    for (key, item) in entries {
        let Some(key_name) = value::as_str(key) else {
            heap::release_roots(roots);
            return type_error("type() namespace keys must be strings");
        };
        if RESERVED.contains(&key_name) {
            continue;
        }
        has_orig_bases |= key_name == "__orig_bases__";
        if value::as_function(item).is_some() {
            methods.push((key_name.to_string(), item, hydro_ir::MethodKind::Normal));
        } else {
            attrs.push((key_name.to_string(), item));
        }
    }
    if !has_orig_bases {
        let orig = value::tuple_new(base_items.clone());
        let orig_roots = heap::root_values(&[orig]);
        attrs.push(("__orig_bases__".to_string(), orig));
        heap::release_roots(orig_roots);
    }
    let annotations_value = value::dict_new(annotations);
    let annotations_roots = heap::root_values(&[annotations_value]);
    attrs.push(("__annotations__".to_string(), annotations_value));

    let required_value = value::frozenset_new(required);
    let required_roots = heap::root_values(&[required_value]);
    attrs.push(("__required_keys__".to_string(), required_value));
    let optional_value = value::frozenset_new(optional);
    let optional_roots = heap::root_values(&[optional_value]);
    attrs.push(("__optional_keys__".to_string(), optional_value));
    let readonly_value = value::frozenset_new(readonly);
    let readonly_roots = heap::root_values(&[readonly_value]);
    attrs.push(("__readonly_keys__".to_string(), readonly_value));
    let mutable_value = value::frozenset_new(mutable);
    let mutable_roots = heap::root_values(&[mutable_value]);
    attrs.push(("__mutable_keys__".to_string(), mutable_value));
    attrs.push(("__total__".to_string(), total));

    let meta = typed_dict_metaclass();
    let mut created = NONE;
    if !exc::pending() {
        let meta_roots = heap::root_values(&[meta]);
        created = value::class_new_multi_without_hooks(
            name_text, new_bases, meta, methods, attrs,
        );
        heap::release_roots(meta_roots);
    }
    heap::release_roots(mutable_roots);
    heap::release_roots(readonly_roots);
    heap::release_roots(optional_roots);
    heap::release_roots(required_roots);
    heap::release_roots(annotations_roots);
    heap::release_roots(roots);
    created
}

/// Whether a class (or an ancestor) is named `name`. Hydro represents
/// `Protocol`/`TypedDict` as native placeholder classes, so the ancestry is
/// the available runtime marker.
fn class_chain_contains(class: i64, name: &str) -> bool {
    let class = value::builtin_type_class(class).unwrap_or(class);
    value::as_class(class).is_some_and(|state| {
        state.name == name
            || state
                .mro
                .iter()
                .any(|&current| value::as_class(current).is_some_and(|base| base.name == name))
    })
}

/// `typing.is_typeddict(tp)` plus the construction dispatch used by
/// `builtins`: a class created by `_TypedDictMeta` (including the
/// `typing_extensions` flavour that only records the field metadata) is a
/// TypedDict. Non-classes are always false, like `isinstance(tp,
/// _TypedDictMeta)`.
pub(crate) fn is_typeddict_class(tp: i64) -> bool {
    if value::as_class(tp).is_none() {
        return false;
    }
    // Construction must dispatch to the dict factory only for real TypedDicts.
    // The metaclass name alone is not enough: a regular class constructed under
    // `_TypedDictMeta` still calls the metaclass `__call__`. The TypedDict key
    // sets are installed by every TypedDict builder and inherited by subclasses,
    // so they identify real TypedDicts without matching a user class named
    // `TypedDict` or `_TypedDict` through its base chain. Metadata-less
    // TypedDict subclasses created directly under the native `_TypedDictMeta`
    // are accepted only through that base chain and their metaclass, so a plain
    // user class named `TypedDict` (metaclass `type`) stays a regular class.
    if value::class_display_name(tp) == Some("TypedDict") {
        return false;
    }
    value::class_lookup(tp, "__required_keys__").is_some()
        || value::class_lookup(tp, "__optional_keys__").is_some()
        || (is_typed_dict_metaclass(value::class_metaclass(tp))
            && (class_chain_contains(tp, "TypedDict")
                || class_chain_contains(tp, "_TypedDict")))
}

fn is_typeddict(tp: i64) -> bool {
    if value::as_class(tp).is_none() {
        return false;
    }
    // Compare the *visible* name: `_TypedDictMeta` renames every class it
    // creates, so the frozen name `"TypedDict"` never identifies the
    // functional-syntax result.
    if value::class_display_name(tp) == Some("TypedDict") {
        return false;
    }
    is_typed_dict_metaclass(value::class_metaclass(tp))
        || class_chain_contains(tp, "TypedDict")
        || class_chain_contains(tp, "_TypedDict")
        || value::class_lookup(tp, "__required_keys__").is_some()
        || value::class_lookup(tp, "__optional_keys__").is_some()
}

/// Identity of a built-in runtime-checkable `typing.Supports*` protocol.
///
/// CPython defines these as `Protocol` subclasses whose single abstract method
/// names the capability (`__int__`, `__float__`, ...). Hydro materialises them
/// as placeholder classes, so `isinstance` recognises the cached values by name
/// and checks the capability directly (see `builtins::instance_of`).
pub(crate) fn supports_protocol_name(class: i64) -> Option<&'static str> {
    let name = value::class_display_name(class)?;
    let supported = matches!(
        name,
        "SupportsInt"
            | "SupportsFloat"
            | "SupportsIndex"
            | "SupportsBytes"
            | "SupportsAbs"
            | "SupportsComplex"
            | "SupportsRound"
    );
    (supported && class == placeholder_class(name)).then_some(name)
}

/// `typing.is_protocol(tp)`: a class marked `_is_protocol` (typing_extensions
/// sets the marker explicitly) or one deriving from `Protocol`. `Protocol`
/// itself is not a protocol.
fn is_protocol(tp: i64) -> bool {
    if value::as_class(tp).is_none() {
        return false;
    }
    if value::class_display_name(tp) == Some("Protocol") {
        return false;
    }
    if let Some(value::ClassEntry::Attr(marker)) = value::class_lookup(tp, "_is_protocol") {
        return value::truthy(marker);
    }
    class_chain_contains(tp, "Protocol")
}

/// `typing.get_protocol_members(tp)`: the names a protocol declares, walked
/// over the MRO while skipping `Protocol`/`Generic`/`object` and the special
/// attributes CPython excludes. Hydro has one set value type, so the result
/// is a set (the observable behaviour of CPython's frozenset).
fn get_protocol_members(tp: i64) -> i64 {
    if !is_protocol(tp) {
        return type_error(&format!("{} is not a Protocol", value::repr(tp)));
    }
    let mut names: Vec<&str> = Vec::new();
    for &current in &value::class_mro(tp) {
        let Some(state) = value::as_class(current) else {
            continue;
        };
        if matches!(state.name.as_str(), "Protocol" | "Generic" | "object") {
            continue;
        }
        for (name, _, _) in &state.methods {
            if !name.starts_with("_abc_") && !EXCLUDED_ATTRIBUTES.contains(&name.as_str()) {
                names.push(name.as_str());
            }
        }
        for (name, _) in &state.attrs {
            if !name.starts_with("_abc_") && !EXCLUDED_ATTRIBUTES.contains(&name.as_str()) {
                names.push(name.as_str());
            }
        }
    }
    names.sort_unstable();
    names.dedup();
    let items: Vec<i64> = names
        .into_iter()
        .map(|name| value::str_alloc(name.to_string()))
        .collect();
    let roots = heap::root_values(&items);
    let set = value::set_new(items);
    heap::release_roots(roots);
    set
}

/// `@override`: identity decorator that records `__override__ = True` when the
/// target has a writable attribute surface (functions and classes do; C-level
/// callables/instances may not, exactly like CPython's silent skip).
fn override_marker(method: i64) -> i64 {
    let _ = methods::setattr(method, b"__override__".as_ptr(), "__override__".len(), TRUE);
    if exc::pending() {
        exc::clear();
    }
    method
}

/// Name stamped by `no_type_check`.
const NO_TYPE_CHECK_ATTRIBUTE: &str = "__no_type_check__";

/// Depth guard for [`stamp_no_type_check_members`]: a class attribute may
/// reference the class itself, and CPython's `dir()`-style walk must
/// terminate.
const MAX_NO_TYPE_CHECK_DEPTH: usize = 16;

/// `typing.no_type_check(arg)`: marks a callable as exempt from type checking
/// and returns it unchanged.
///
/// CPython sets `arg.__no_type_check__ = True`; for a class it first walks the
/// class's own members (directly defined functions and nested classes) and
/// stamps those. Native callables and scalars reject the assignment with
/// `AttributeError`, exactly as CPython does (its `except TypeError` does not
/// cover that).
fn no_type_check_call(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut target = args.first().copied();
    for (keyword, item) in keywords {
        if keyword != "arg" {
            return type_error(&format!(
                "no_type_check() got an unexpected keyword argument '{keyword}'"
            ));
        }
        if target.is_some() {
            return type_error("no_type_check() got multiple values for argument 'arg'");
        }
        target = Some(*item);
    }
    let Some(target) = target else {
        return type_error("no_type_check() missing required argument 'arg' (pos 1)");
    };
    no_type_check_value(target)
}

fn no_type_check_value(target: i64) -> i64 {
    let roots = heap::root_values(&[target]);
    if value::as_class(target).is_some() {
        stamp_no_type_check_members(target, 0);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        value::class_set_attr(target, NO_TYPE_CHECK_ATTRIBUTE.to_string(), TRUE);
        heap::release_roots(roots);
        return target;
    }
    let _ = methods::setattr(
        target,
        NO_TYPE_CHECK_ATTRIBUTE.as_ptr(),
        NO_TYPE_CHECK_ATTRIBUTE.len(),
        TRUE,
    );
    let pending = exc::pending();
    heap::release_roots(roots);
    if pending {
        NONE
    } else {
        target
    }
}

/// Stamps `__no_type_check__` on a class's own namespace (its methods,
/// function attributes and nested classes). Inherited members are untouched,
/// matching CPython's direct-definition filter.
fn stamp_no_type_check_members(class: i64, depth: usize) {
    if depth > MAX_NO_TYPE_CHECK_DEPTH {
        return;
    }
    for (_, item) in value::class_namespace(class) {
        stamp_no_type_check_member(item, depth);
    }
}

fn stamp_no_type_check_member(item: i64, depth: usize) {
    if value::as_class(item).is_some() {
        // CPython recurses with the full decorator, so the nested class is
        // stamped as well as its own members.
        stamp_no_type_check_members(item, depth + 1);
        value::class_set_attr(item, NO_TYPE_CHECK_ATTRIBUTE.to_string(), TRUE);
        return;
    }
    if value::as_function(item).is_some() {
        stamp_no_type_check_function(item);
        return;
    }
    // A `classmethod`/`staticmethod`/`property` descriptor holds its callable
    // in `target` or the property components; CPython stamps `__func__`.
    let Some(state) = value::as_descriptor(item) else {
        return;
    };
    match state.kind {
        value::DescriptorKind::Property => {
            for function in [state.fget(), state.fset(), state.fdel()] {
                if function != NONE && value::as_function(function).is_some() {
                    stamp_no_type_check_function(function);
                }
            }
        }
        value::DescriptorKind::Classmethod | value::DescriptorKind::Staticmethod => {
            stamp_no_type_check_member(state.target, depth + 1);
        }
        value::DescriptorKind::TypeAnnotations => {}
    }
}

/// Stamps one class-member function. A member the runtime cannot annotate (a
/// native callable) is skipped instead of failing the whole decorator, like
/// CPython skipping objects that are not directly defined in the class.
fn stamp_no_type_check_function(function: i64) {
    let _ = methods::setattr(
        function,
        NO_TYPE_CHECK_ATTRIBUTE.as_ptr(),
        NO_TYPE_CHECK_ATTRIBUTE.len(),
        TRUE,
    );
    if exc::pending() {
        exc::clear();
    }
}

/// `typing.no_type_check_decorator(decorator)` (deprecated; removed in CPython
/// 3.15): wraps `decorator` so every result it produces is passed through
/// [`no_type_check_value`].
fn no_type_check_decorator_call(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut decorator = args.first().copied();
    for (keyword, item) in keywords {
        match keyword.as_str() {
            "decorator" => {
                if decorator.is_some() {
                    return type_error(
                        "no_type_check_decorator() got multiple values for argument 'decorator'",
                    );
                }
                decorator = Some(*item);
            }
            other => {
                return type_error(&format!(
                    "no_type_check_decorator() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    let Some(decorator) = decorator else {
        return type_error(
            "no_type_check_decorator() missing required argument 'decorator' (pos 1)",
        );
    };
    let roots = heap::root_values(&[decorator]);
    let _ = crate::modules::warnings::warn_category(
        "'typing.no_type_check_decorator' is deprecated and slated for removal in Python 3.15",
        DEPRECATION_WARNING,
    );
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let wrapper = value::closure_new_with_flags(
        wrapped_decorator_entry as *const () as usize,
        0,
        "wrapped_decorator".to_string(),
        vec![decorator],
        value::FUNCTION_FLAG_VARARGS,
    );
    heap::release_roots(roots);
    wrapper
}

/// Body of the `no_type_check_decorator` wrapper.
///
/// The varargs wrapper buffer is `[tagged total, <captured decorator>,
/// user args...]` (see `builtins::call`'s `FunctionBody::Wrapper` arm).
extern "C" fn wrapped_decorator_entry(argv: *const i64) -> i64 {
    // SAFETY: the wrapper ABI always supplies the tagged count and the one
    // capture before the user arguments.
    let total = value::as_integer(unsafe { *argv }).unwrap_or(1).max(1) as usize;
    let decorator = unsafe { *argv.add(1) };
    let argc = total.saturating_sub(1);
    let args: Vec<i64> = (0..argc)
        .map(|index| unsafe { *argv.add(2 + index) })
        .collect();
    let roots = heap::root_values(&args);
    let decorator_roots = heap::root_values(&[decorator]);
    let decorated = crate::builtins::call(decorator, args.len(), args.as_ptr());
    let result = if exc::pending() {
        decorated
    } else {
        no_type_check_value(decorated)
    };
    heap::release_roots(decorator_roots);
    heap::release_roots(roots);
    result
}

/// `typing.__all__`: the public names this runtime's `typing` module exports.
///
/// Built from the central spec so the list cannot drift from the module
/// surface: public function names first, then public constants. Private
/// (`_`-prefixed) names and `__all__` itself are omitted, like CPython.
fn typing_all() -> i64 {
    let Some(spec) = hydro_ir::stdlib::module("typing") else {
        return value::list_new(Vec::new());
    };
    let mut names: Vec<&'static str> = Vec::new();
    for function in spec.functions {
        if !function.name.starts_with('_') && !names.contains(&function.name) {
            names.push(function.name);
        }
    }
    for constant in spec.constants {
        if constant.name == "__all__" || constant.name.starts_with('_') {
            continue;
        }
        if !names.contains(&constant.name) {
            names.push(constant.name);
        }
    }
    let items: Vec<i64> = names
        .into_iter()
        .map(|name| value::str_alloc(name.to_string()))
        .collect();
    let roots = heap::root_values(&items);
    let list = value::list_new(items);
    heap::release_roots(roots);
    list
}

/// A `frozenset`-shaped constant. Hydro has one set value type, so the
/// constant is a set built once and cached (membership/iteration are what
/// `typing_extensions` uses it for).
fn string_set(key: &str, names: &[&str]) -> i64 {
    let key = format!("typing.{key}");
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return cached;
    }
    let items: Vec<i64> = names
        .iter()
        .map(|name| value::str_alloc((*name).to_string()))
        .collect();
    let roots = heap::root_values(&items);
    let set = value::set_new(items);
    let set_roots = heap::root_values(&[set]);
    crate::core::globals::registry_set(&key, set);
    heap::release_roots(set_roots);
    heap::release_roots(roots);
    set
}

/// The cached `ParamSpec`/`TypeVarTuple` class. Both CPython classes store a
/// name plus keyword-only variance/default flags; the runtime keeps the same
/// attributes so annotations and `repr` see a usable placeholder.
fn typevar_like_class(name: &str) -> i64 {
    let key = format!("typing.{name}");
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return cached;
    }
    let signature = vec![
        value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "name".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        },
    ];
    let init = value::native_function_new("typing", "_typevar_like_init", usize::MAX);
    value::function_set_signature(init, signature);
    value::function_set_full_entry(init, typevar_like_init_entry as *const () as usize);
    let repr = value::native_function_new("typing", "_typevar_like_repr", usize::MAX);
    value::function_set_signature(
        repr,
        vec![value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        }],
    );
    value::function_set_full_entry(repr, typevar_like_repr_entry as *const () as usize);
    let mut methods = vec![
        ("__init__".to_string(), init),
        ("__repr__".to_string(), repr),
    ];
    if name == "TypeVarTuple" {
        // CPython's `TypeVarTuple` is iterable: iterating it yields
        // `Unpack[Ts]`. That is what makes a variadic alias value such as
        // `type X[*Ts] = tuple[*Ts]` evaluate (`tuple[*Ts]` evaluates the
        // starred operand through `tuple()`), and the same protocol serves
        // runtime-evaluated PEP 646 annotations.
        let iter = value::native_function_new("typing", "_typevar_tuple_iter", usize::MAX);
        value::function_set_signature(
            iter,
            vec![value::ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            }],
        );
        value::function_set_full_entry(iter, typevar_tuple_iter_entry as *const () as usize);
        methods.push(("__iter__".to_string(), iter));
    }
    let class = value::class_new(name.to_string(), NONE, methods);
    crate::core::globals::registry_set(&key, class);
    class
}

/// `TypeVarTuple.__iter__`: yields the single member `Unpack[Ts]`.
extern "C" fn typevar_tuple_iter_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` first.
    let this = unsafe { *argv };
    // The caller's argument buffer is not a GC root, so root the receiver
    // before the first allocation (`constant` builds the `Unpack` class).
    let roots = heap::root_values(&[this]);
    let unpack = constant("Unpack");
    if exc::pending() {
        heap::release_roots(roots);
        return unpack;
    }
    let unpack_roots = heap::root_values(&[unpack]);
    // `typing.Unpack[Ts]` subscripts the special form, which builds the named
    // alias (a `_GenericAlias` whose origin is `Unpack`).
    let item = crate::core::container::subscript(unpack, this);
    if exc::pending() {
        heap::release_roots(unpack_roots);
        heap::release_roots(roots);
        return item;
    }
    let item_roots = heap::root_values(&[item]);
    let items = value::tuple_new(vec![item]);
    let items_roots = heap::root_values(&[items]);
    let iter = crate::core::iter::iter_new(items);
    heap::release_roots(items_roots);
    heap::release_roots(item_roots);
    heap::release_roots(unpack_roots);
    heap::release_roots(roots);
    iter
}

/// `ParamSpec(name, *, bound=None, covariant=False, contravariant=False,
/// infer_variance=False, default=...)` / `TypeVarTuple(name, *, default=...)`.
extern "C" fn typevar_like_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes `self`, `name`, then `**kwargs`.
    let instance = unsafe { *argv };
    let name = unsafe { *argv.add(1) };
    let kwargs = unsafe { *argv.add(2) };
    let Some(name_text) = value::as_str(name) else {
        return type_error("type parameter name must be a str");
    };
    let mut attributes: Vec<(String, i64)> = vec![
        (
            "__name__".to_string(),
            value::str_alloc(name_text.to_string()),
        ),
        ("__bound__".to_string(), NONE),
        ("__covariant__".to_string(), FALSE),
        ("__contravariant__".to_string(), FALSE),
        ("__infer_variance__".to_string(), FALSE),
        ("__default__".to_string(), NONE),
    ];
    if let Some(pairs) = value::as_dict(kwargs) {
        for (key, item) in pairs {
            let Some(keyword) = value::as_str(*key) else {
                return type_error("keyword names must be str");
            };
            match keyword {
                "bound" => attributes[1].1 = *item,
                "covariant" => attributes[2].1 = value::bool_value(value::truthy(*item)),
                "contravariant" => attributes[3].1 = value::bool_value(value::truthy(*item)),
                "infer_variance" => attributes[4].1 = value::bool_value(value::truthy(*item)),
                "default" => attributes[5].1 = *item,
                other => {
                    return type_error(&format!(
                        "{}() got an unexpected keyword argument '{other}'",
                        value::instance_class_name(instance).unwrap_or("type parameter")
                    ))
                }
            }
        }
    }
    let values: Vec<i64> = attributes.iter().map(|(_, item)| *item).collect();
    let roots = heap::root_values(&values);
    for (name, item) in &attributes {
        value::instance_setattr(instance, name.clone(), *item);
    }
    heap::release_roots(roots);
    // `P.args` / `P.kwargs`: each is a `ParamSpecArgs`/`ParamSpecKwargs`
    // instance whose `__origin__` is the owning `ParamSpec`, so
    // `get_origin(P.args) is P` and specialised aliases can substitute them.
    let roots = heap::root_values(&[instance]);
    if value::instance_class_value(instance) == Some(typevar_like_class("ParamSpec")) {
        let args = paramspec_arg_instance(instance, "args");
        let args_roots = heap::root_values(&[args]);
        let kwargs_value = paramspec_arg_instance(instance, "kwargs");
        let kw_roots = heap::root_values(&[kwargs_value]);
        value::instance_setattr(instance, "args".to_string(), args);
        value::instance_setattr(instance, "kwargs".to_string(), kwargs_value);
        heap::release_roots(kw_roots);
        heap::release_roots(args_roots);
    }
    heap::release_roots(roots);
    NONE
}

fn paramspec_arg_instance(origin: i64, kind: &str) -> i64 {
    let class_name = if kind == "args" {
        "ParamSpecArgs"
    } else {
        "ParamSpecKwargs"
    };
    let class = cached_class(class_name);
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, origin]);
    value::instance_setattr(instance, "__origin__".to_string(), origin);
    heap::release_roots(roots);
    instance
}

/// `repr(ParamSpec('P')) == '~P'`.
fn typevar_like_repr(instance: i64) -> i64 {
    let name = value::instance_attr(instance, "__name__")
        .and_then(value::as_str)
        .unwrap_or("?");
    value::str_alloc(format!("~{name}"))
}

extern "C" fn typevar_like_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` first.
    typevar_like_repr(unsafe { *argv })
}

/// The cached `TypeVar` class.
///
/// CPython creates a fresh type variable on every call. The class is shared so
/// `isinstance(t, TypeVar)` and `from typing import TypeVar` keep working,
/// while each construction allocates its own instance and attributes.
fn typevar_class() -> i64 {
    let key = "typing.TypeVar";
    if let Some(cached) = crate::core::globals::registry_get(key) {
        return cached;
    }
    let signature = vec![
        value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "name".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "constraints".to_string(),
            kind: ParamKind::VarArg,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        },
    ];
    let init = value::native_function_new("typing", "_typevar_init", usize::MAX);
    value::function_set_signature(init, signature);
    value::function_set_full_entry(init, typevar_init_entry as *const () as usize);
    let repr = value::native_function_new("typing", "_typevar_repr", usize::MAX);
    value::function_set_signature(
        repr,
        vec![value::ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        }],
    );
    value::function_set_full_entry(repr, typevar_repr_entry as *const () as usize);
    let class = value::class_new(
        "TypeVar".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init),
            ("__repr__".to_string(), repr),
            // `T.__typing_subst__(arg)` validates and returns the argument;
            // generic alias subscription uses the same validation.
            (
                "__typing_subst__".to_string(),
                entry_method(
                    "_typevar_subst",
                    &["self", "arg"],
                    typevar_subst_entry as *const () as usize,
                ),
            ),
            (
                "__or__".to_string(),
                entry_method(
                    "_typevar_or",
                    &["self", "other"],
                    typevar_or_entry as *const () as usize,
                ),
            ),
            (
                "__ror__".to_string(),
                entry_method(
                    "_typevar_ror",
                    &["self", "other"],
                    typevar_ror_entry as *const () as usize,
                ),
            ),
        ],
    );
    crate::core::globals::registry_set(key, class);
    class
}

/// `TypeVar.__typing_subst__(arg)`: `None` becomes `NoneType`; anything that
/// cannot be a type argument raises `TypeError`.
extern "C" fn typevar_subst_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the argument.
    let instance = unsafe { *argv };
    let arg = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[instance, arg]);
    let result = if !is_valid_substitution(arg) {
        type_error(&format!(
            "Subscripted generics cannot be used with class and instance checks: {}",
            value::repr(arg)
        ))
    } else if arg == NONE {
        none_type()
    } else {
        arg
    };
    heap::release_roots(roots);
    result
}

/// `T | other`: build a union with the type variable. `types::union_new`
/// accepts type variables as members (unlike the class-operand `|` path).
extern "C" fn typevar_or_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[left, right]);
    let union = crate::modules::types::union_new(&[left, right]);
    heap::release_roots(roots);
    union
}

/// `other | T`: the reflected union keeps the operand order.
extern "C" fn typevar_ror_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    let roots = heap::root_values(&[left, right]);
    let union = crate::modules::types::union_new(&[right, left]);
    heap::release_roots(roots);
    union
}

/// `TypeVar.__init__(self, name, *constraints, **kwargs)`.
///
/// The class-call binder passes `constraints` as a list (`*args`) and the
/// keyword flags as a dict (`**kwargs`).
extern "C" fn typevar_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes one slot per declared parameter.
    let instance = unsafe { *argv };
    let name = unsafe { *argv.add(1) };
    let constraints = unsafe { *argv.add(2) };
    let kwargs = unsafe { *argv.add(3) };
    populate_type_var(instance, name, constraints, kwargs)
}

/// Stores CPython's type-variable attributes on a fresh instance.
fn populate_type_var(instance: i64, name: i64, constraints: i64, kwargs: i64) -> i64 {
    let Some(name_text) = value::as_str(name) else {
        return type_error(&format!(
            "TypeVar() argument 'name' must be str, not {}",
            value::type_name(name)
        ));
    };
    let name_text = name_text.to_string();
    // Constraints arrive as a list from `*args`; the attribute is a tuple.
    let constraints: Vec<i64> = value::as_list(constraints)
        .or_else(|| value::as_tuple(constraints))
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let mut bound = NONE;
    let mut covariant = false;
    let mut contravariant = false;
    let mut infer_variance = false;
    let mut default = NONE;
    let mut module = None;
    if let Some(pairs) = value::as_dict(kwargs) {
        for (key, item) in pairs {
            let Some(keyword) = value::as_str(*key) else {
                return type_error("keyword names must be str");
            };
            match keyword {
                "bound" => bound = *item,
                "covariant" => covariant = value::truthy(*item),
                "contravariant" => contravariant = value::truthy(*item),
                "infer_variance" => infer_variance = value::truthy(*item),
                "default" => default = *item,
                "module" => module = Some(*item),
                other => {
                    return type_error(&format!(
                        "TypeVar() got an unexpected keyword argument '{other}'"
                    ))
                }
            }
        }
    }
    if covariant && contravariant {
        return exc::raise_with_message(VALUE_ERROR, "Bivariant types are not supported.");
    }
    let name_value = value::str_alloc(name_text);
    let name_roots = heap::root_values(&[instance, name_value, bound, default]);
    let module = module.unwrap_or_else(|| value::str_alloc("typing".to_string()));
    let module_roots = heap::root_values(&[module]);
    let constraints = value::tuple_new(constraints);
    let constraint_roots = heap::root_values(&[constraints]);
    for (name, item) in [
        ("__name__", name_value),
        ("__constraints__", constraints),
        ("__bound__", bound),
        ("__covariant__", value::bool_value(covariant)),
        ("__contravariant__", value::bool_value(contravariant)),
        ("__infer_variance__", value::bool_value(infer_variance)),
        ("__default__", default),
        ("__module__", module),
    ] {
        value::instance_setattr(instance, name.to_string(), item);
    }
    heap::release_roots(constraint_roots);
    heap::release_roots(module_roots);
    heap::release_roots(name_roots);
    NONE
}

/// `repr(TypeVar('T')) == '~T'`.
fn typevar_repr(instance: i64) -> i64 {
    let name = value::instance_attr(instance, "__name__")
        .and_then(value::as_str)
        .unwrap_or("?");
    value::str_alloc(format!("~{name}"))
}

extern "C" fn typevar_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` first.
    typevar_repr(unsafe { *argv })
}

/// `typing.TypeVar(name, *constraints, *, bound=None, covariant=False,
/// contravariant=False, infer_variance=False, default=None, module=None)`
/// through the module-call path.
fn new_typevar(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut name = args.first().copied();
    let mut extra: Vec<(i64, i64)> = Vec::new();
    for (keyword, item) in keywords {
        if keyword == "name" {
            if name.is_some() {
                return type_error("TypeVar() got multiple values for argument 'name'");
            }
            name = Some(*item);
        } else {
            extra.push((value::str_alloc(keyword.clone()), *item));
        }
    }
    let Some(name) = name else {
        return type_error("TypeVar() missing required argument 'name'");
    };
    let constraints = args.get(1..).unwrap_or_default().to_vec();
    let constraints = value::list_new(constraints);
    let roots = heap::root_values(&[name, constraints]);
    let kwargs = value::dict_new(extra);
    let kwargs_roots = heap::root_values(&[kwargs]);
    let instance = value::instance_new(typevar_class());
    let slots = [instance, name, constraints, kwargs];
    let instance_roots = heap::root_values(&slots);
    let result = typevar_init_entry(slots.as_ptr());
    heap::release_roots(instance_roots);
    heap::release_roots(kwargs_roots);
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    instance
}

/// `typing.TypeAliasType` (PEP 695) as a real class value.
///
/// Hydro lowers `type X = expr` eagerly, so an alias instance carries the
/// evaluated value instead of re-evaluating it on first attribute access. The
/// attribute surface matches CPython 3.14 (`__name__`, `__value__`,
/// `__type_params__`, `__parameters__`, `__module__`), `repr` is the alias
/// name, and `__getitem__` builds a generic alias for a generic `type X[T]` so
/// `X[int]` yields an alias carrying `__origin__`/`__args__`. Subscripting a
/// non-generic alias raises CPython's `TypeError`.
fn type_alias_type_class() -> i64 {
    let key = "typing.TypeAliasType";
    if let Some(cached) = crate::core::globals::registry_get(key) {
        return cached;
    }
    let self_param = || value::ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    };
    let signature = vec![
        self_param(),
        value::ParamMeta {
            name: "name".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "value".to_string(),
            kind: ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: Some(NONE),
        },
    ];
    let init = value::native_function_new("typing", "_type_alias_type_init", usize::MAX);
    value::function_set_signature(init, signature);
    value::function_set_full_entry(init, init_type_alias_type as *const () as usize);
    let repr = value::native_function_new("typing", "_type_alias_type_repr", usize::MAX);
    value::function_set_signature(repr, vec![self_param()]);
    value::function_set_full_entry(repr, type_alias_type_repr_entry as *const () as usize);
    let getitem = value::native_function_new("typing", "_type_alias_type_getitem", usize::MAX);
    value::function_set_signature(
        getitem,
        vec![
            self_param(),
            value::ParamMeta {
                name: "parameters".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(getitem, type_alias_type_getitem_entry as *const () as usize);
    let class = value::class_new(
        "TypeAliasType".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init),
            ("__repr__".to_string(), repr),
            ("__getitem__".to_string(), getitem),
        ],
    );
    crate::core::globals::registry_set(key, class);
    class
}

/// True when `v` is a `typing.TypeAliasType` instance (a PEP 695 alias).
///
/// `types.UnionType` accepts aliases as `|` members; the check reads the
/// cached class from the registry so an ordinary instance never allocates it.
pub(crate) fn is_type_alias_value(v: i64) -> bool {
    let Some(class) = value::instance_class_value(v) else {
        return false;
    };
    crate::core::globals::registry_get("typing.TypeAliasType") == Some(class)
}

/// True when `v` participates in PEP 604 `A | B` unions as a typing object.
///
/// CPython's `TypeVar` and `ParamSpec` define `__or__`, and a `NewType`
/// instance is a type-like union member. `TypeVarTuple` is deliberately
/// excluded: CPython's has no `__or__`, so `Ts | int` raises `TypeError`.
pub(crate) fn is_union_member_value(v: i64) -> bool {
    let Some(class) = value::instance_class_value(v) else {
        return false;
    };
    matches!(
        value::class_display_name(class),
        Some("TypeVar" | "ParamSpec" | "NewType")
    )
}

/// The canonical `typing.Union` class native union values report as their
/// `__origin__` (CPython 3.14 unified `typing.Union` and `types.UnionType`).
pub(crate) fn union_origin() -> i64 {
    placeholder_class("Union")
}

/// `typing._collect_parameters`: the free type variables of an alias or union
/// argument list, used for `__parameters__`.
pub(crate) fn collect_parameters(v: i64) -> i64 {
    collect_type_vars(v)
}

/// `union_value[parameters]`: substitutes the free type variables of a native
/// `A | B` union, rebuilding the union (`(int | T)[str]` is `int | str`).
///
/// CPython's `types.UnionType.__getitem__` accepts exactly one argument per
/// free parameter and rejects other substitutions with the usual
/// "Subscripted generics cannot be used with class and instance checks"
/// message.
pub(crate) fn union_getitem(union_value: i64, index: i64) -> i64 {
    let Some(params) = value::instance_attr(union_value, "__parameters__")
        .and_then(value::as_tuple)
        .map(|items| items.to_vec())
    else {
        return type_error("There are no type variables left in this union");
    };
    if params.is_empty() {
        return type_error(&format!(
            "There are no type variables left in {}",
            value::repr(union_value)
        ));
    }
    let items = subscript_args(index);
    if items.len() != params.len() {
        return type_error(&format!(
            "Too many arguments for {}; actual {} expected {}",
            value::repr(union_value),
            items.len(),
            params.len()
        ));
    }
    for item in &items {
        if !is_valid_substitution(*item) {
            return type_error(&format!(
                "Subscripted generics cannot be used with class and instance checks: {}",
                value::repr(*item)
            ));
        }
    }
    let Some(args) = value::instance_attr(union_value, "__args__")
        .and_then(value::as_tuple)
        .map(|items| items.to_vec())
    else {
        return type_error("union has no arguments");
    };
    let mapping: Vec<(i64, i64)> = params.into_iter().zip(items).collect();
    let roots = heap::root_values(&[union_value]);
    let mut substituted = Vec::with_capacity(args.len());
    for item in &args {
        substituted.push(substitute_type(*item, &mapping, 0));
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
    }
    let item_roots = heap::root_values(&substituted);
    let result = crate::modules::types::union_new(&substituted);
    heap::release_roots(item_roots);
    heap::release_roots(roots);
    result
}

/// The cached `typing._GenericAlias` class, which is what
/// `types.GenericAlias` is in CPython: every builtin/typing parameterized
/// alias is an instance of it.
pub(crate) fn generic_alias_class_value() -> i64 {
    cached_class("_GenericAlias")
}

/// Whether `class` is the cached `_GenericAlias` class, i.e. the value
/// `types.GenericAlias` names and the target of
/// `__class_getitem__ = classmethod(types.GenericAlias)`.
pub(crate) fn is_generic_alias_class(class: i64) -> bool {
    // `types.GenericAlias` is a thin subclass of `_GenericAlias` whose display
    // name is the public spelling; calling either builds an alias.
    // The name check keeps the registry lookups off the instantiation path of
    // every ordinary class, and the registry comparison identifies the native
    // class objects rather than a user class that merely shares the name.
    if value::as_class(class).is_none() {
        return false;
    }
    match value::class_display_name(class) {
        Some("_GenericAlias") => {
            crate::core::globals::registry_get("typing._GenericAlias") == Some(class)
        }
        Some("GenericAlias") => {
            crate::core::globals::registry_get("types.GenericAlias.class") == Some(class)
                || crate::core::globals::registry_get("typing._GenericAlias") == Some(class)
        }
        _ => false,
    }
}

/// Whether `class` is the `typing.NamedTuple` special-form class.
pub(crate) fn is_namedtuple_class(class: i64) -> bool {
    value::class_display_name(class) == Some("NamedTuple")
        && value::as_class(class).is_some()
        && class == placeholder_class("NamedTuple")
}

/// `typing.NamedTuple(typename, fields=None, /, *, rename=False,
/// defaults=None, module=None)`: the functional spelling.
///
/// CPython implements it as `collections.namedtuple` plus annotations, so the
/// class-producing work is delegated to the native `namedtuple` builder. The
/// `fields` iterable may hold bare names or `(name, type)` pairs (urllib3's
/// `Url` uses the latter).
pub(crate) fn namedtuple_functional(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(&typename) = args.first() else {
        return type_error("NamedTuple() missing required argument 'typename'");
    };
    if value::as_str(typename).is_none() {
        return type_error("NamedTuple() argument 1 must be a string");
    }
    let field_arg = args.get(1).copied().unwrap_or(NONE);
    let accumulator = value::list_new(Vec::new());
    let roots = heap::root_values(&[typename, field_arg, accumulator]);
    if field_arg != NONE {
        let iterator = crate::iter::iter_new(field_arg);
        if crate::exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        loop {
            let mut item = NONE;
            let produced = crate::iter::iter_next(iterator, &mut item);
            if crate::exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
            if produced != 1 {
                break;
            }
            let item_roots = heap::root_values(std::slice::from_ref(&item));
            let name = if value::as_str(item).is_some() {
                item
            } else {
                let pair = value::as_tuple(item)
                    .or_else(|| value::as_list(item))
                    .map(|items| items.to_vec());
                match pair {
                    Some(items) if items.len() == 2 && value::as_str(items[0]).is_some() => items[0],
                    _ => {
                        heap::release_roots(item_roots);
                        heap::release_roots(roots);
                        return type_error(
                            "NamedTuple() expects a list of strings, or a list of (name, type) pairs",
                        );
                    }
                }
            };
            crate::container::list_append(accumulator, name);
            heap::release_roots(item_roots);
            if crate::exc::pending() {
                heap::release_roots(roots);
                return NONE;
            }
        }
    }
    let mut rename = NONE;
    let mut defaults = NONE;
    for (name, value) in keywords {
        match name.as_str() {
            "rename" => rename = *value,
            "defaults" => defaults = *value,
            // `module` only records `__module__`; the class name and fields
            // are unaffected for this runtime.
            "module" => {}
            other => {
                heap::release_roots(roots);
                return type_error(&format!(
                    "NamedTuple() got an unexpected keyword argument '{other}'"
                ));
            }
        }
    }
    let call_args = [typename, accumulator, rename, defaults];
    let result = crate::modules::collections::call("namedtuple", &call_args);
    heap::release_roots(roots);
    result
}

/// `types.GenericAlias(origin, args)`: the parameterized-alias constructor.
///
/// Cython and `_collections_abc` install it as a classmethod
/// (`__class_getitem__ = classmethod(types.GenericAlias)`), so calling it with
/// `(cls, item)` must build the same `_GenericAlias` shape the native
/// `list[int]` spelling produces.
pub(crate) fn generic_alias_call(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(&origin) = args.first() else {
        return type_error("GenericAlias() missing required argument 'origin' (pos 1)");
    };
    let Some(&parameters) = args.get(1) else {
        return type_error("GenericAlias() missing required argument 'args' (pos 2)");
    };
    if let Some((keyword, _)) = keywords.first() {
        return type_error(&format!(
            "GenericAlias() got an unexpected keyword argument '{keyword}'"
        ));
    }
    let origin = value::normalize_class_base(origin);
    let roots = heap::root_values(&[origin, parameters]);
    let alias = generic_alias_of(origin, parameters);
    heap::release_roots(roots);
    alias
}

/// `TypeAliasType(name, value, *, type_params=(), module=...)`.
///
/// `module` is Hydro-specific: CPython derives the defining module from the
/// caller frame, which a native class cannot inspect, so the lowering passes
/// the compilation unit's name explicitly. A direct CPython-shaped call falls
/// back to the entry module.
extern "C" fn init_type_alias_type(argv: *const i64) -> i64 {
    // SAFETY: the class-call binder passes one slot per declared parameter.
    let instance = unsafe { *argv };
    let name = unsafe { *argv.add(1) };
    let value_arg = unsafe { *argv.add(2) };
    let kwargs = unsafe { *argv.add(3) };
    let mut type_params = value::tuple_new(Vec::new());
    let mut module = NONE;
    if let Some(pairs) = value::as_dict(kwargs) {
        for (key, item) in pairs {
            let Some(keyword) = value::as_str(*key) else {
                return type_error("keyword names must be str");
            };
            match keyword {
                "type_params" => type_params = *item,
                "module" => module = *item,
                other => {
                    return type_error(&format!(
                        "typealias() got an unexpected keyword argument '{other}'"
                    ))
                }
            }
        }
    }
    let roots = heap::root_values(&[instance, name, value_arg, type_params, module]);
    let result = populate_type_alias(instance, name, value_arg, type_params, module);
    heap::release_roots(roots);
    result
}

/// Stores the CPython `TypeAliasType` attributes on a fresh instance.
fn populate_type_alias(
    instance: i64,
    name: i64,
    value_arg: i64,
    type_params: i64,
    module: i64,
) -> i64 {
    let Some(name_text) = value::as_str(name) else {
        return type_error(&format!(
            "typealias() argument 'name' must be str, not {}",
            value::type_name(name)
        ));
    };
    let name = value::str_alloc(name_text.to_string());
    if value::as_tuple(type_params).is_none() {
        return type_error("type_params must be a tuple");
    }
    let module = if value::as_str(module).is_some() {
        module
    } else if module == NONE {
        value::str_alloc("__main__".to_string())
    } else {
        return type_error(&format!(
            "typealias() argument 'module' must be str, not {}",
            value::type_name(module)
        ));
    };
    let roots = heap::root_values(&[instance, name, value_arg, type_params, module]);
    for (attribute, item) in [
        ("__name__", name),
        ("__value__", value_arg),
        ("__type_params__", type_params),
        ("__parameters__", type_params),
        ("__module__", module),
    ] {
        value::instance_setattr(instance, attribute.to_string(), item);
    }
    heap::release_roots(roots);
    NONE
}

/// `typing._type_alias_new(name, value, type_params, module)`: the lowering
/// target for `type X = expr` / `type X[T] = expr`.
fn new_type_alias(args: &[i64]) -> i64 {
    let name = args.first().copied().unwrap_or(NONE);
    let value_arg = args.get(1).copied().unwrap_or(NONE);
    let type_params = args.get(2).copied().unwrap_or(NONE);
    let module = args.get(3).copied().unwrap_or(NONE);
    let instance = value::instance_new(type_alias_type_class());
    let roots = heap::root_values(&[instance, name, value_arg, type_params, module]);
    let result = populate_type_alias(instance, name, value_arg, type_params, module);
    if !exc::pending() {
        // Marks an alias produced by the `type X = ...` lowering, whose value
        // CPython evaluates lazily (see [`type_alias_getitem`]).
        value::instance_setattr(instance, "__hydro_lowered__".to_string(), TRUE);
    }
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    instance
}

/// `repr(alias) == alias.__name__` (CPython 3.14).
extern "C" fn type_alias_type_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` first.
    let instance = unsafe { *argv };
    match value::instance_attr(instance, "__name__") {
        Some(name) if value::as_str(name).is_some() => name,
        _ => value::str_alloc("TypeAliasType".to_string()),
    }
}

extern "C" fn type_alias_type_getitem_entry(argv: *const i64) -> i64 {
    // SAFETY: the method binder passes `self` then the index operand.
    let instance = unsafe { *argv };
    let parameters = unsafe { *argv.add(1) };
    type_alias_getitem(instance, parameters)
}

/// `alias[parameters]`: only a generic alias (`type X[T] = ...`) accepts one.
///
/// Hydro lowers PEP 695 aliases eagerly. A recursive value such as
/// `type R = dict[str, R]` therefore resolves its self-reference to `None`
/// during lowering, and a later `type G[X] = dict[str, R[X]]` would raise the
/// "Only generic type aliases are subscriptable" error that CPython only
/// reports lazily, on `__value__` access. Aliases created by the PEP 695
/// lowering are therefore allowed to build a parameterized alias even without
/// declared type parameters; the `TypeAliasType(...)` constructor keeps the
/// strict CPython behaviour.
fn type_alias_getitem(alias: i64, parameters: i64) -> i64 {
    let generic = value::instance_attr(alias, "__type_params__")
        .and_then(value::as_tuple)
        .is_some_and(|items| !items.is_empty());
    if !generic && value::instance_attr(alias, "__hydro_lowered__").is_none() {
        return type_error("Only generic type aliases are subscriptable");
    }
    generic_alias_of(alias, parameters)
}

/// A module constant cached in the process-wide registry for one heap
/// generation. The registry is a GC root, so a value only the registry names
/// stays alive until `heap::reset` invalidates it.
fn cached_constant(key: &str, build: impl FnOnce() -> i64) -> i64 {
    let generation_key = format!("{key}.generation");
    let generation =
        value::encode_int(i64::try_from(heap::generation()).unwrap_or(i64::MAX)).unwrap_or(NONE);
    if crate::core::globals::registry_get(&generation_key) == Some(generation) {
        if let Some(cached) = crate::core::globals::registry_get(key) {
            return cached;
        }
    }
    let built = build();
    if exc::pending() {
        return built;
    }
    let roots = heap::root_values(&[built]);
    crate::core::globals::registry_set(key, built);
    crate::core::globals::registry_set(&generation_key, generation);
    heap::release_roots(roots);
    built
}

/// `typing._cleanups`: CPython's module-level list of cache-clearing
/// callbacks. The test suite iterates it (`for f in typing._cleanups: f()`),
/// so the value is a real, identity-stable list; Hydro registers no lazy
/// caches of its own, leaving it empty.
fn cleanups_list() -> i64 {
    cached_constant("typing._cleanups", || value::list_new(Vec::new()))
}

/// The pre-defined type variables CPython's `typing` module exports:
/// `T`, `KT`, `VT` (not in `__all__`) and the constrained `AnyStr`.
fn typing_typevar_constant(name: &str) -> Option<i64> {
    if !matches!(name, "T" | "KT" | "VT" | "AnyStr") {
        return None;
    }
    let key = format!("typing.constant.{name}");
    Some(cached_constant(&key, || {
        let text = value::str_alloc(name.to_string());
        let roots = heap::root_values(&[text]);
        let args = if name == "AnyStr" {
            vec![
                text,
                value::builtin_function_new(Builtin::Str),
                value::builtin_function_new(Builtin::Bytes),
            ]
        } else {
            vec![text]
        };
        let arg_roots = heap::root_values(&args);
        let instance = new_typevar(&args, &[]);
        heap::release_roots(arg_roots);
        heap::release_roots(roots);
        instance
    }))
}

/// Materialises the module constant `name`.
pub(crate) fn constant(name: &str) -> i64 {
    if name == "_generic_alias_eq" {
        return entry_method(
            "_generic_alias_eq",
            &["self", "other"],
            alias_eq_entry as *const () as usize,
        );
    }
    if name == "_generic_alias_ne" {
        return entry_method(
            "_generic_alias_ne",
            &["self", "other"],
            alias_ne_entry as *const () as usize,
        );
    }
    if name == "TYPE_CHECKING" {
        return FALSE;
    }
    if name == "_cleanups" {
        return cleanups_list();
    }
    if let Some(typevar) = typing_typevar_constant(name) {
        return typevar;
    }
    if name == "ForwardRef" {
        return forward_ref_class();
    }
    // `TypedDict` is a functional factory carrying `__mro_entries__`, and
    // `_TypedDictMeta` is the real metaclass its classes use.
    if name == "TypedDict" {
        return typed_dict_factory();
    }
    if name == "_TypedDictMeta" {
        return typed_dict_metaclass();
    }
    if name == "TypeAliasType" {
        return type_alias_type_class();
    }
    if name == "ParamSpec" || name == "TypeVarTuple" {
        return typevar_like_class(name);
    }
    if name == "NoDefault" || name == "NoExtraItems" {
        return sentinel(name);
    }
    if CLASSES.contains(&name) {
        return placeholder_class(name);
    }
    if CACHED_CLASSES.contains(&name) {
        return cached_class(name);
    }
    match name {
        "EXCLUDED_ATTRIBUTES" => string_set("EXCLUDED_ATTRIBUTES", EXCLUDED_ATTRIBUTES),
        "_prohibited" => string_set("_prohibited", PROHIBITED_ATTRIBUTES),
        "_ASSERT_NEVER_REPR_MAX_LENGTH" => {
            value::encode_int(ASSERT_NEVER_REPR_MAX_LENGTH).unwrap_or(NONE)
        }
        "__all__" => typing_all(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'typing' has no attribute '{name}'"),
        ),
    }
}

/// Dispatches a native `typing` function. Arity is enforced by the central
/// spec before this point.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        // CPython's signature is `cast(typ, val)`; the value argument wins.
        "cast" => args.get(1).copied().unwrap_or(NONE),
        // `assert_never(arg, /)` marks unreachable code: it always raises.
        "assert_never" => assert_never(args.first().copied().unwrap_or(NONE)),
        "runtime_checkable" => args.first().copied().unwrap_or(NONE),
        // `@overload` records the stub for `get_overloads`; the callable is
        // returned so a direct call still reaches the annotated body.
        "overload" => overload(args.first().copied().unwrap_or(NONE)),
        // `@no_type_check` is the identity decorator that stamps
        // `__no_type_check__` (recursively on a class's own members).
        "no_type_check" => no_type_check_call(args, &[]),
        "no_type_check_decorator" => no_type_check_decorator_call(args, &[]),
        "get_overloads" => get_overloads(args.first().copied().unwrap_or(NONE)),
        "clear_overloads" => clear_overloads(),
        "disjoint_base" => disjoint_base(args.first().copied().unwrap_or(NONE)),
        // PEP 695/type-assertion helpers: the value argument is returned
        // unchanged. `reveal_type` prints a diagnostic in CPython, but the
        // runtime's contract here is the identity result (the frontend
        // already consumes annotations and emits no reveal diagnostics).
        "assert_type" => args.first().copied().unwrap_or(NONE),
        "reveal_type" => args.first().copied().unwrap_or(NONE),
        "override" => override_marker(args.first().copied().unwrap_or(NONE)),
        "is_typeddict" => value::bool_value(is_typeddict(args.first().copied().unwrap_or(NONE))),
        "is_protocol" => value::bool_value(is_protocol(args.first().copied().unwrap_or(NONE))),
        "get_protocol_members" => get_protocol_members(args.first().copied().unwrap_or(NONE)),
        "_ConcatenateGenericAlias" => concatenate_generic_alias_new(args, &[]),
        // `TypeVar` carries the full type-parameter attribute set; the
        // frontend still consumes annotations itself, but the value is real
        // enough for `repr`/attribute introspection.
        "TypeVar" => new_typevar(args, &[]),
        // Lowering target for a PEP 695 `type X = expr` statement.
        "_type_alias_new" => new_type_alias(args),
        // `NewType("Name", tp)` returns a callable NewType instance carrying
        // `__supertype__` (CPython 3.10+ class semantics).
        "NewType" => new_newtype(args, &[]),
        "get_type_hints" => get_type_hints(args, &[]),
        "_get_defaults" => get_defaults(args.first().copied().unwrap_or(NONE)),
        "get_args" => alias_args(args.first().copied().unwrap_or(NONE)),
        "get_origin" => alias_origin(args.first().copied().unwrap_or(NONE)),
        // The class-level method entry can also be reached through the native
        // module dispatcher when a generic alias is compared during `Union`
        // construction.
        "_generic_alias_eq" => alias_eq_entry(args.as_ptr()),
        "_generic_alias_ne" => alias_ne_entry(args.as_ptr()),
        // `@final` is a marker in this runtime: annotations are not enforced.
        "final" => args.first().copied().unwrap_or(NONE),
        "dataclass_transform" => {
            value::identity_function_new("typing.dataclass_transform.<locals>.decorator")
        }
        "ForwardRef" => new_forward_ref(args, &[]),
        "_deprecation_warning_for_no_type_params_passed" => no_type_params(args, &[]),
        "evaluate_forward_ref" => evaluate_forward_ref(args, &[]),
        "ParamSpec" | "TypeVarTuple" => new_typevar_like(function, args, &[]),
        "_tp_cache" => tp_cache(args, &[]),
        "_type_convert" => type_convert(args, &[]),
        "_type_check" => type_check(args, &[]),
        "_type_repr" => type_repr(args.first().copied().unwrap_or(NONE)),
        "_eval_type" => eval_type(args, &[]),
        "_is_param_expr" => value::bool_value(is_param_expr(args.first().copied().unwrap_or(NONE))),
        "_deduplicate" => deduplicate(args, &[]),
        "_generic_class_getitem" => generic_class_getitem(args),
        "_collect_type_vars" => collect_type_vars(args.first().copied().unwrap_or(NONE)),
        "_collect_parameters" => collect_type_vars(args.first().copied().unwrap_or(NONE)),
        "_check_generic" => NONE,
        "_overload_dummy" => exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "You should not call an overloaded function. A series of @overload-decorated \
             functions outside a stub module should always be followed by an implementation \
             that is not @overload-ed.",
        ),
        "_typevar_like_repr" => typevar_like_repr(args.first().copied().unwrap_or(NONE)),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'typing' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware dispatch.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "_ConcatenateGenericAlias" => concatenate_generic_alias_new(args, keywords),
        "ForwardRef" => new_forward_ref(args, keywords),
        "_deprecation_warning_for_no_type_params_passed" => no_type_params(args, keywords),
        "evaluate_forward_ref" => evaluate_forward_ref(args, keywords),
        "ParamSpec" | "TypeVarTuple" => new_typevar_like(function, args, keywords),
        "TypeVar" => new_typevar(args, keywords),
        "NewType" => new_newtype(args, keywords),
        "_tp_cache" => tp_cache(args, keywords),
        "_type_convert" => type_convert(args, keywords),
        "_type_check" => type_check(args, keywords),
        "_eval_type" => eval_type(args, keywords),
        "_deduplicate" => deduplicate(args, keywords),
        "dataclass_transform" => {
            value::identity_function_new("typing.dataclass_transform.<locals>.decorator")
        }
        "no_type_check" => no_type_check_call(args, keywords),
        "no_type_check_decorator" => no_type_check_decorator_call(args, keywords),
        "get_type_hints" => get_type_hints(args, keywords),
        "_get_defaults" => get_defaults(args.first().copied().unwrap_or(NONE)),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'typing' has no attribute '{function}'"),
        ),
    }
}

/// `typing.assert_never(arg, /)`: the branch this call sits in is statically
/// unreachable, so reaching it is a bug. Raises `AssertionError` with the
/// argument's `repr`, truncated to `_ASSERT_NEVER_REPR_MAX_LENGTH` characters
/// exactly like CPython.
fn assert_never(arg: i64) -> i64 {
    let limit = usize::try_from(ASSERT_NEVER_REPR_MAX_LENGTH).unwrap_or(usize::MAX);
    let mut value = value::repr(arg);
    if let Some((cut, _)) = value.char_indices().nth(limit) {
        value.truncate(cut);
        value.push_str("...");
    }
    exc::raise_with_message(
        ASSERTION_ERROR,
        &format!("Expected code to be unreachable, but got: {value}"),
    )
}

/// Binds positional arguments plus keyword pairs for a fixed parameter list.
///
/// Returns `Err` with the pending `None` when a name is unknown/duplicated or
/// an argument is missing. `required` bounds how many leading parameters must
/// be present.
fn bind_parameters(
    function: &str,
    params: &[&str],
    required: usize,
    args: &[i64],
    keywords: &[(String, i64)],
) -> Result<Vec<Option<i64>>, i64> {
    if args.len() > params.len() {
        return Err(type_error(&format!(
            "{function}() takes at most {} arguments ({} given)",
            params.len(),
            args.len()
        )));
    }
    let mut slots: Vec<Option<i64>> = vec![None; params.len()];
    for (index, argument) in args.iter().enumerate() {
        slots[index] = Some(*argument);
    }
    for (name, item) in keywords {
        let Some(index) = params.iter().position(|param| param == name) else {
            return Err(type_error(&format!(
                "{function}() got an unexpected keyword argument '{name}'"
            )));
        };
        if slots[index].is_some() {
            return Err(type_error(&format!(
                "{function}() got multiple values for argument '{name}'"
            )));
        }
        slots[index] = Some(*item);
    }
    for (index, name) in params.iter().enumerate().take(required) {
        if slots[index].is_none() {
            return Err(type_error(&format!(
                "{function}() missing required argument '{name}'"
            )));
        }
    }
    Ok(slots)
}

/// `typing.ParamSpec(name, *, ...)` / `typing.TypeVarTuple(name, *, ...)`.
fn new_typevar_like(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut name = args.first().copied();
    if args.len() > 1 {
        return type_error(&format!(
            "{function}() takes 1 positional argument but {} were given",
            args.len()
        ));
    }
    let mut extra: Vec<(i64, i64)> = Vec::new();
    for (keyword, item) in keywords {
        if keyword == "name" {
            if name.is_some() {
                return type_error(&format!(
                    "{function}() got multiple values for argument 'name'"
                ));
            }
            name = Some(*item);
        } else {
            extra.push((value::str_alloc(keyword.clone()), *item));
        }
    }
    let Some(name) = name else {
        return type_error(&format!("{function}() missing required argument 'name'"));
    };
    let class = typevar_like_class(function);
    let kwargs = value::dict_new(extra);
    let instance = value::instance_new(class);
    let slots = [instance, name, kwargs];
    let roots = heap::root_values(&slots);
    let result = typevar_like_init_entry(slots.as_ptr());
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    instance
}

/// `typing._tp_cache(func=None, /, *, typed=False)`: identity decorator used
/// by the special-form classes.
fn tp_cache(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > 1 {
        return type_error("_tp_cache() takes at most 1 argument");
    }
    for (name, _) in keywords {
        if name != "typed" {
            return type_error(&format!(
                "_tp_cache() got an unexpected keyword argument '{name}'"
            ));
        }
    }
    match args.first() {
        Some(function) => *function,
        None => value::identity_function_new("typing._tp_cache.<locals>.decorator"),
    }
}

/// `typing._type_convert(arg, module=None, *, allow_special_forms=False,
/// owner=None)`.
fn type_convert(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let params = ["arg", "module", "allow_special_forms", "owner"];
    let Ok(slots) = bind_parameters("_type_convert", &params, 1, args, keywords) else {
        return NONE;
    };
    convert_annotation(
        slots[0].unwrap_or(NONE),
        slots[1].unwrap_or(NONE),
        value::bool_value(value::truthy(slots[2].unwrap_or(NONE))),
    )
}

/// `typing._type_check(arg, msg, is_argument=True, module=None, *,
/// allow_special_forms=False, owner=None)`: converts `None`/strings like
/// CPython and otherwise returns the value unchanged (Hydro stores
/// annotations without evaluating them).
fn type_check(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let params = [
        "arg",
        "msg",
        "is_argument",
        "module",
        "allow_special_forms",
        "owner",
    ];
    let Ok(slots) = bind_parameters("_type_check", &params, 2, args, keywords) else {
        return NONE;
    };
    convert_annotation(
        slots[0].unwrap_or(NONE),
        slots[3].unwrap_or(NONE),
        value::bool_value(value::truthy(slots[4].unwrap_or(NONE))),
    )
}

/// `None` becomes `NoneType` and a string becomes a `ForwardRef`, matching
/// CPython's `_type_convert`.
fn convert_annotation(arg: i64, module: i64, allow_special_forms: i64) -> i64 {
    if arg == NONE {
        return crate::modules::types::constant("NoneType");
    }
    if value::as_str(arg).is_some() {
        let is_class = value::bool_value(value::truthy(allow_special_forms));
        return new_forward_ref(&[arg, module, NONE, TRUE, is_class], &[]);
    }
    arg
}

/// `typing._type_repr(obj)`: shortened rendering for types and functions.
fn type_repr(obj: i64) -> i64 {
    if let Some(name) = value::class_display_name(obj) {
        return value::str_alloc(name.to_string());
    }
    if let Some(function) = value::as_function(obj) {
        return value::str_alloc(function.name.clone());
    }
    value::str_alloc(value::repr(obj))
}

/// `typing.get_type_hints(obj, globalns=None, localns=None,
/// include_extras=False, *, format=None)`.
///
/// Hydro stores annotations only when a program (or a compatibility module)
/// assigns a function/class/module `__annotations__` mapping; the compiler
/// consumes annotations itself and keeps no payload. The helper therefore
/// reports the annotations that actually exist: for classes it merges the
/// MRO base-first (later definitions win, like CPython), for functions it
/// reads the assigned slot, and for modules it reads the module namespace.
/// String annotations are resolved through the supplied scopes when one is
/// given; without scope metadata the string is returned unchanged rather than
/// evaluated against a fabricated namespace. `include_extras` and `format`
/// are accepted for signature compatibility: Hydro does not model
/// `Annotated` stripping or annotationlib formats.
fn get_type_hints(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let params = ["obj", "globalns", "localns", "include_extras", "format"];
    let Ok(slots) = bind_parameters("get_type_hints", &params, 0, args, keywords) else {
        return NONE;
    };
    // Historical runtime behaviour (and the central spec's minimum): a call
    // with no object reports "no annotations" instead of inventing one.
    let Some(obj) = slots[0] else {
        return value::dict_new(Vec::new());
    };
    let globalns = slots[1].unwrap_or(NONE);
    let localns = slots[2].unwrap_or(NONE);
    let hints = value::dict_new(Vec::new());
    let roots = heap::root_values(&[hints, obj]);
    let mut merged: Vec<(String, i64)> = Vec::new();
    if let Some(state) = value::as_class(obj) {
        let mut chain = state.mro.clone();
        chain.reverse();
        chain.push(obj);
        for base in chain {
            if let Some(value::ClassEntry::Attr(annotations)) =
                value::class_lookup(base, "__annotations__")
            {
                if let Some(pairs) = value::as_dict(annotations) {
                    for (name, annotation) in pairs {
                        if let Some(name) = value::as_str(*name) {
                            merged.push((name.to_string(), *annotation));
                        }
                    }
                }
            }
        }
    } else if value::as_function(obj).is_some() {
        if let Some(annotations) = value::function_annotations(function_metadata_target(obj)) {
            if let Some(pairs) = value::as_dict(annotations) {
                for (name, annotation) in pairs {
                    if let Some(name) = value::as_str(*name) {
                        merged.push((name.to_string(), *annotation));
                    }
                }
            }
        }
    } else if let Some(module) = value::as_module(obj) {
        if let Some(annotations) = crate::core::globals::lookup(module.name(), "__annotations__") {
            if let Some(pairs) = value::as_dict(annotations) {
                for (name, annotation) in pairs {
                    if let Some(name) = value::as_str(*name) {
                        merged.push((name.to_string(), *annotation));
                    }
                }
            }
        }
    } else {
        let rendered = value::repr(obj);
        heap::release_roots(roots);
        return type_error(&format!("{rendered} does not have annotations"));
    }
    for (name, annotation) in merged {
        let resolved = resolve_hint(annotation, globalns, localns);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let key = value::str_alloc(name);
        let entry_roots = heap::root_values(&[key, resolved]);
        container::dict_set(hints, key, resolved);
        heap::release_roots(entry_roots);
    }
    heap::release_roots(roots);
    hints
}

/// Resolves one annotation value against the scopes `get_type_hints` was
/// given. CPython uses a single dict for both scopes when only one is passed.
fn resolve_hint(annotation: i64, globalns: i64, localns: i64) -> i64 {
    let Some(text) = value::as_str(annotation) else {
        return annotation;
    };
    if globalns == NONE && localns == NONE {
        // No scope metadata: a string annotation cannot be evaluated without a
        // compiler, so it is reported as written instead of guessed.
        return annotation;
    }
    let (globals, locals) = if globalns == NONE {
        (localns, localns)
    } else if localns == NONE {
        (globalns, globalns)
    } else {
        (globalns, localns)
    };
    match resolve_name(text, globals, locals) {
        Ok(Some(resolved)) => resolved,
        Ok(None) => annotation,
        Err(raised) => raised,
    }
}

/// Resolves a bound method to the function whose metadata backs its
/// `__code__`/`__defaults__`/`__annotations__` in CPython.
fn function_metadata_target(obj: i64) -> i64 {
    let Some(function) = value::as_function(obj) else {
        return obj;
    };
    let value::FunctionBody::BoundMethod {
        receiver, method, ..
    } = &function.body
    else {
        return obj;
    };
    let class = value::instance_class_value(*receiver)
        .or_else(|| value::as_class(*receiver).map(|_| *receiver));
    let Some(class) = class else {
        return obj;
    };
    match value::class_lookup(class, method) {
        Some(value::ClassEntry::Method(_, target)) => target,
        Some(value::ClassEntry::Attr(target)) if value::as_function(target).is_some() => target,
        _ => obj,
    }
}

/// `typing._get_defaults(func)`: the function's default arguments by name.
///
/// CPython builds this from `__defaults__` and `__kwdefaults__`; Hydro keeps
/// the same information in every function value's parameter metadata, so
/// parameter names with a recorded default (positional, positional-only and
/// keyword-only alike) become the mapping. Callables without metadata report
/// an empty mapping instead of failing.
fn get_defaults(obj: i64) -> i64 {
    let obj = function_metadata_target(obj);
    let dict = value::dict_new(Vec::new());
    let roots = heap::root_values(&[dict, obj]);
    for param in value::function_signature(obj) {
        if !matches!(
            param.kind,
            ParamKind::Positional | ParamKind::PosOnly | ParamKind::KwOnly
        ) {
            continue;
        }
        let Some(default) = param.default else {
            continue;
        };
        let key = value::str_alloc(param.name.clone());
        let entry_roots = heap::root_values(&[key, default]);
        container::dict_set(dict, key, default);
        heap::release_roots(entry_roots);
    }
    heap::release_roots(roots);
    dict
}

/// `typing._eval_type(t, globalns, localns, ...)`: evaluates a `ForwardRef`
/// through the supplied namespaces; other annotations are returned unchanged.
fn eval_type(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let params = [
        "t",
        "globalns",
        "localns",
        "type_params",
        "recursive_guard",
        "format",
        "owner",
        "parent_fwdref",
        "prefer_fwd_module",
    ];
    let Ok(slots) = bind_parameters("_eval_type", &params, 1, args, keywords) else {
        return NONE;
    };
    let target = slots[0].unwrap_or(NONE);
    let Some(text) = forward_ref_text(target) else {
        return target;
    };
    let globals = slots[1].unwrap_or(NONE);
    let locals = slots[2].unwrap_or(NONE);
    match resolve_name(&text, globals, locals) {
        Ok(Some(value)) => value,
        Ok(None) => exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            &format!(
                "typing._eval_type() cannot evaluate the forward reference {text:?} in Hydro: \
                 only plain (dotted) names supported by the runtime can be resolved"
            ),
        ),
        Err(error) => error,
    }
}

/// `typing._is_param_expr(arg)`.
fn is_param_expr(arg: i64) -> bool {
    if value::as_tuple(arg).is_some() || value::as_list(arg).is_some() {
        return true;
    }
    let class = value::instance_class_value(arg);
    if class == Some(typevar_like_class("ParamSpec")) {
        return true;
    }
    if class == Some(cached_class("ParamSpecArgs"))
        || class == Some(cached_class("ParamSpecKwargs"))
    {
        return true;
    }
    if class == Some(cached_class("_ConcatenateGenericAlias")) {
        return true;
    }
    // `...` (the `Ellipsis` singleton) is also a parameter expression.
    let ellipsis = crate::modules::module_get_by_name("builtins", "Ellipsis");
    if !exc::pending() && arg == ellipsis {
        return true;
    }
    if exc::pending() {
        exc::clear();
    }
    false
}

/// `typing._deduplicate(params, *, unhashable_fallback=False)`:
/// `dict.fromkeys(params)` preserving first-occurrence order.
fn deduplicate(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    for (name, _) in keywords {
        if name != "unhashable_fallback" {
            return type_error(&format!(
                "_deduplicate() got an unexpected keyword argument '{name}'"
            ));
        }
    }
    if args.len() > 1 {
        return type_error("_deduplicate() takes 1 argument");
    }
    let params = args.first().copied().unwrap_or(NONE);
    let items: Vec<i64> = if let Some(items) = value::as_tuple(params) {
        items.to_vec()
    } else if let Some(items) = value::as_list(params) {
        items.to_vec()
    } else {
        return type_error(&format!(
            "'{}' object is not iterable",
            value::type_name(params)
        ));
    };
    let dict = value::dict_new(Vec::new());
    let roots = heap::root_values(&[dict]);
    let empty: &[(i64, i64)] = &[];
    for item in items {
        let entries = value::as_dict(dict).unwrap_or(empty);
        if container::dict_find(entries, item).is_none() {
            container::dict_set(dict, item, NONE);
            if exc::pending() {
                break;
            }
        }
    }
    heap::release_roots(roots);
    dict
}

/// `typing._generic_class_getitem(cls, args)`: builds a `_GenericAlias`
/// instance carrying `__origin__`/`__args__`.
fn generic_class_getitem(args: &[i64]) -> i64 {
    let cls = args.first().copied().unwrap_or(NONE);
    let parameters = args.get(1).copied().unwrap_or(NONE);
    generic_alias_of(cls, parameters)
}

/// Builds a `typing._GenericAlias` with `origin` and `parameters` (one
/// argument when `parameters` is not a tuple). Shared by the `typing` alias
/// constructors, [`builtin_generic_subscript`] and
/// [`generic_class_subscript`].
///
/// CPython's `_GenericAlias.__init__` derives `__parameters__` from the
/// arguments, so `C[int]` reports no parameters while `C[T]` keeps `T`.
fn generic_alias_of(origin: i64, parameters: i64) -> i64 {
    let items: Vec<i64> = match value::as_tuple(parameters) {
        Some(items) => items.to_vec(),
        None => vec![parameters],
    };
    generic_alias_build(origin, items, None)
}

/// Builds the alias a class's `__class_getitem__` returns for `origin[index]`.
///
/// CPython's `Field[int]`/`InitVar[int]` install `types.GenericAlias` as the
/// classmethod hook, so the result carries `__origin__`/`__args__` exactly
/// like the native alias built here. The inputs live in the caller's frame
/// while the builder allocates, so root them for the duration of the call.
pub(crate) fn generic_alias_of_class(origin: i64, index: i64) -> i64 {
    let roots = heap::root_values(&[origin, index]);
    let alias = generic_alias_of(origin, index);
    heap::release_roots(roots);
    alias
}

/// Builds a `_GenericAlias` with an explicit argument list and, for a `typing`
/// spelling, the recorded display name (`typing.List[int]`). The name also
/// distinguishes a typing alias from a `types.GenericAlias`-shaped one during
/// equality and hashing.
fn generic_alias_build(origin: i64, items: Vec<i64>, name: Option<&str>) -> i64 {
    let class = cached_class("_GenericAlias");
    let args_tuple = value::tuple_new(items);
    let roots = heap::root_values(&[origin, args_tuple, class]);
    let collected = collect_type_vars(args_tuple);
    let parameter_roots = heap::root_values(&[collected]);
    let display = name.map(|name| {
        let text = value::str_alloc(name.to_string());
        (text, heap::root_values(&[text]))
    });
    let instance = value::instance_new(class);
    value::instance_setattr(instance, "__origin__".to_string(), origin);
    value::instance_setattr(instance, "__args__".to_string(), args_tuple);
    value::instance_setattr(instance, "__parameters__".to_string(), collected);
    value::instance_setattr(instance, "__unpacked__".to_string(), FALSE);
    if let Some((text, _)) = display.as_ref() {
        value::instance_setattr(instance, "_name".to_string(), *text);
    }
    if let Some((_, roots)) = display {
        heap::release_roots(roots);
    }
    heap::release_roots(parameter_roots);
    heap::release_roots(roots);
    instance
}

/// Builtin class values that accept type parameters: CPython serves
/// `tuple[int, ...]`, `list[str]`, `dict[str, int]`, `set[T]`,
/// `frozenset[T]` and `type[T]` through `__class_getitem__`.
fn is_generic_builtin(builtin: Builtin) -> bool {
    matches!(
        builtin,
        Builtin::Tuple
            | Builtin::List
            | Builtin::Dict
            | Builtin::Set
            | Builtin::Frozenset
            | Builtin::Type
    )
}

/// `tuple[int, ...]` and friends: a builtin class value subscribed with type
/// parameters. Returns `None` for any other value, so non-generic builtins
/// (`print[int]`) keep raising `TypeError`.
///
/// The bare names lower to `FunctionBody::Builtin`; the `builtins` module
/// attribute (`builtins.list[int]`) is a native function over the same
/// constructor. CPython builds a `types.GenericAlias`; Hydro's aliases carry
/// the same `__origin__`/`__args__` attributes as the `typing` aliases, so
/// `typing.get_origin`/`get_args` and `repr` agree with them.
pub(crate) fn builtin_generic_subscript(obj: i64, index: i64) -> Option<i64> {
    let function = value::as_function(obj)?;
    let generic = match &function.body {
        value::FunctionBody::Builtin(builtin) => is_generic_builtin(*builtin),
        value::FunctionBody::Native { module, name } if *module == "builtins" => {
            Builtin::from_name(name).is_some_and(is_generic_builtin)
        }
        _ => false,
    };
    if !generic {
        return None;
    }
    Some(generic_alias_of(obj, index))
}

/// `C[int]` for a PEP 695 generic class (`class C[T]: ...`).
///
/// The frontend stores the runtime parameter tuple as the class attribute
/// `__type_params__`, and CPython serves the subscription through
/// `Generic.__class_getitem__`, which builds a `typing._GenericAlias` whose
/// origin is the class. `None` means "not a generic class": the caller keeps
/// its existing tolerance (the class value itself), so ordinary classes stay
/// subscriptable without changing their meaning.
///
/// The lookup follows the MRO like ordinary attribute access: CPython's
/// `__class_getitem__`/`__type_params__` are inherited, so a subclass of a
/// generic class specializes its base's parameters.
pub(crate) fn generic_class_subscript(class: i64, index: i64) -> Option<i64> {
    // The special forms pydantic introspects answer with real alias
    // metadata. The name gate keeps the identity lookups off ordinary class
    // subscripts; the identity check keeps a user class that merely shares a
    // name (`class Literal: ...`) out of the special forms.
    if let Some(name) = value::class_display_name(class) {
        let special = match name {
            "Literal" if class == placeholder_class("Literal") => Some(literal_alias(class, index)),
            "Union" if class == placeholder_class("Union") => Some(union_alias(class, index)),
            "Optional" if class == placeholder_class("Optional") => Some(optional_alias(index)),
            "Annotated" if class == placeholder_class("Annotated") => Some(annotated_alias(index)),
            _ => None,
        };
        if let Some(alias) = special {
            return Some(alias);
        }
        if CLASSES.contains(&name) && class == placeholder_class(name) {
            // `typing.Generic[T]`: a generic alias over the `Generic` base.
            if name == "Generic" {
                if value::as_tuple(index).is_some_and(|items| items.is_empty()) {
                    return Some(type_error(
                        "Too few arguments for typing.Generic; actual 0, expected at least 1",
                    ));
                }
                return Some(typing_named_alias(name, class, index));
            }
            // The parameterized typing aliases (`typing.List[int]`,
            // `typing.Mapping[str, int]`) carry the real origin and the
            // typing spelling, so `repr`, `get_origin`/`get_args` and
            // `__parameters__` match CPython.
            if let Some(origin) = typing_alias_origin(name) {
                return Some(typing_named_alias(name, origin, index));
            }
            // Unparameterized special forms (`Final[int]`, `ClassVar[int]`,
            // `Unpack[Ts]`, protocol aliases such as `SupportsInt[int]` and
            // the IO spellings) use the form itself as the origin.
            if special_form_origin(name) {
                return Some(typing_named_alias(name, class, index));
            }
        }
    }
    // `class C(Generic[T])` (and `Protocol[T]`): CPython inherits
    // `__class_getitem__` from `Generic`, so a subclass subscribes even
    // though Hydro stores no `__type_params__` for the pre-PEP-695 spelling.
    // The generic bases are typing placeholders; a plain class never matches.
    if typing_generic_base(class) {
        return Some(generic_alias_of(class, index));
    }
    let params = match value::class_lookup(class, "__type_params__")? {
        value::ClassEntry::Attr(params) => params,
        value::ClassEntry::Method(..) => return None,
    };
    if value::as_tuple(params)?.is_empty() {
        return None;
    }
    Some(generic_alias_of(class, index))
}

/// Whether `class` derives from a typing generic base (`Generic`/`Protocol`).
///
/// These placeholders carry no `__class_getitem__` method in Hydro, so an
/// explicit MRO check stands in for CPython's inherited classmethod.
fn typing_generic_base(class: i64) -> bool {
    let generic = placeholder_class("Generic");
    let protocol = placeholder_class("Protocol");
    value::class_mro(class)
        .into_iter()
        .any(|ancestor| ancestor == generic || ancestor == protocol)
}

/// Origin value of a bare `typing` parameterized alias (`List` → `list`), or
/// `None` for a name that is not a container/ABC alias.
fn typing_alias_origin(name: &str) -> Option<i64> {
    // CPython serves `typing.ContextManager`/`typing.AsyncContextManager` from
    // `typing.__getattr__` as deprecated aliases whose origin is the matching
    // `contextlib` abstract manager. Resolve them here so both subscription
    // (`ContextManager[int]`) and `get_origin` agree with CPython.
    match name {
        "ContextManager" => {
            return crate::modules::contextlib::contextlib_class_value(
                "contextlib",
                "AbstractContextManager",
            );
        }
        "AsyncContextManager" => {
            return crate::modules::contextlib::contextlib_class_value(
                "contextlib",
                "AbstractAsyncContextManager",
            );
        }
        _ => {}
    }
    Some(match name {
        "List" => value::builtin_function_new(Builtin::List),
        "Dict" => value::builtin_function_new(Builtin::Dict),
        "Set" => value::builtin_function_new(Builtin::Set),
        "FrozenSet" => value::builtin_function_new(Builtin::Frozenset),
        "Tuple" => value::builtin_function_new(Builtin::Tuple),
        "Type" => value::builtin_function_new(Builtin::Type),
        "Callable" => crate::modules::collections_abc::constant("Callable"),
        "Iterable" => crate::modules::collections_abc::constant("Iterable"),
        "Iterator" => crate::modules::collections_abc::constant("Iterator"),
        "Generator" => crate::modules::collections_abc::constant("Generator"),
        "Reversible" => crate::modules::collections_abc::constant("Reversible"),
        "Container" => crate::modules::collections_abc::constant("Container"),
        "Collection" => crate::modules::collections_abc::constant("Collection"),
        "AbstractSet" => crate::modules::collections_abc::constant("Set"),
        "MutableSet" => crate::modules::collections_abc::constant("MutableSet"),
        "Mapping" => crate::modules::collections_abc::constant("Mapping"),
        "MutableMapping" => crate::modules::collections_abc::constant("MutableMapping"),
        "Sequence" => crate::modules::collections_abc::constant("Sequence"),
        "MutableSequence" => crate::modules::collections_abc::constant("MutableSequence"),
        "MappingView" => crate::modules::collections_abc::constant("MappingView"),
        "KeysView" => crate::modules::collections_abc::constant("KeysView"),
        "ItemsView" => crate::modules::collections_abc::constant("ItemsView"),
        "ValuesView" => crate::modules::collections_abc::constant("ValuesView"),
        "Hashable" => crate::modules::collections_abc::constant("Hashable"),
        "Sized" => crate::modules::collections_abc::constant("Sized"),
        "Awaitable" => crate::modules::collections_abc::constant("Awaitable"),
        "Coroutine" => crate::modules::collections_abc::constant("Coroutine"),
        "AsyncIterable" => crate::modules::collections_abc::constant("AsyncIterable"),
        "AsyncIterator" => crate::modules::collections_abc::constant("AsyncIterator"),
        "AsyncGenerator" => crate::modules::collections_abc::constant("AsyncGenerator"),
        "DefaultDict" => crate::modules::module_get_by_name("collections", "defaultdict"),
        "Deque" => crate::modules::module_get_by_name("collections", "deque"),
        "Counter" => crate::modules::module_get_by_name("collections", "Counter"),
        "ChainMap" => crate::modules::module_get_by_name("collections", "ChainMap"),
        "OrderedDict" => crate::modules::module_get_by_name("collections", "OrderedDict"),
        "Pattern" => crate::modules::re::constant("Pattern"),
        "Match" => crate::modules::re::constant("Match"),
        _ => return None,
    })
}

/// Names subscripted through a special form whose alias origin is the form
/// itself (`Final[int].__origin__ is Final`).
fn special_form_origin(name: &str) -> bool {
    matches!(
        name,
        "Final"
            | "ClassVar"
            | "Required"
            | "NotRequired"
            | "ReadOnly"
            | "Unpack"
            | "Concatenate"
            | "TypeGuard"
            | "TypeIs"
            | "TypeForm"
            | "Protocol"
            | "IO"
            | "TextIO"
            | "BinaryIO"
            | "SupportsAbs"
            | "SupportsBytes"
            | "SupportsComplex"
            | "SupportsFloat"
            | "SupportsIndex"
            | "SupportsInt"
            | "SupportsRound"
    )
}

/// `typing.Name[args]`: build the named alias with CPython's argument
/// conventions (`Callable[[int], str]` stores one list argument and `Tuple[()]`
/// has no arguments).
fn typing_named_alias(name: &str, origin: i64, index: i64) -> i64 {
    let items = match name {
        "Callable" => match value::as_tuple(index) {
            Some(pair) if pair.len() == 2 => vec![pair[0], pair[1]],
            _ => vec![index],
        },
        "Tuple" if value::as_tuple(index).is_some_and(|items| items.is_empty()) => Vec::new(),
        _ => subscript_args(index),
    };
    // CPython's `_type_check` turns a string annotation argument into a
    // `ForwardRef` (`typing.List["int"]`), while `list["int"]` keeps the
    // string because `types.GenericAlias` does not type-check.
    let items: Vec<i64> = items.into_iter().map(alias_type_check).collect();
    generic_alias_build(origin, items, Some(name))
}

/// A string type argument becomes a `ForwardRef`, matching `_type_check`.
fn alias_type_check(item: i64) -> i64 {
    if value::as_str(item).is_none() {
        return item;
    }
    let roots = heap::root_values(&[item]);
    let result = new_forward_ref(&[item], &[]);
    heap::release_roots(roots);
    result
}

/// One argument list of a class subscription.
///
/// `X[a, b]` passes the tuple `(a, b)`, while `X[a]` passes `a` itself, so a
/// single-argument subscription must not be mistaken for a one-element tuple.
fn subscript_args(index: i64) -> Vec<i64> {
    match value::as_tuple(index) {
        Some(items) => items.to_vec(),
        None => vec![index],
    }
}

/// Whether two literal/union members are the same value *and* runtime type.
///
/// CPython's `Literal`/`Union` deduplication keys on `(value, type(value))`,
/// so `Literal[True, 1]` keeps both entries while two equal strings keep one.
fn same_member(a: i64, b: i64) -> bool {
    a == b || (container::equals(a, b) && value::type_class(a) == value::type_class(b))
}

/// `types.NoneType`, the class of `None` and a `Union` member.
fn none_type() -> i64 {
    crate::modules::types::constant("NoneType")
}

/// `Literal[...]`: a `_GenericAlias` whose arguments are the literal values.
///
/// Nested `Literal` aliases are spliced into the outer argument list and exact
/// `(value, type)` duplicates are dropped, matching CPython 3.14's
/// `_flatten_literal_params` plus `_deduplicate`.
fn literal_alias(origin: i64, index: i64) -> i64 {
    let args = subscript_args(index);
    let input_roots = heap::root_values(&args);
    let mut flattened: Vec<i64> = Vec::new();
    for item in args {
        if generic_alias_origin(item) == Some(origin) {
            if let Some(inner) = value::instance_attr(item, "__args__").and_then(value::as_tuple) {
                flattened.extend_from_slice(inner);
                continue;
            }
        }
        flattened.push(item);
    }
    let mut unique: Vec<i64> = Vec::with_capacity(flattened.len());
    for item in flattened {
        if !unique.iter().any(|existing| same_member(*existing, item)) {
            unique.push(item);
        }
    }
    let member_roots = heap::root_values(&unique);
    let alias = generic_alias_build(origin, unique, Some("Literal"));
    heap::release_roots(member_roots);
    heap::release_roots(input_roots);
    alias
}

/// Appends one `Union` member, splicing nested `Union` aliases and native
/// `A | B` unions into the outer argument list.
fn flatten_union_member(item: i64, origin: i64, out: &mut Vec<i64>) {
    if generic_alias_origin(item) == Some(origin) {
        if let Some(inner) = value::instance_attr(item, "__args__").and_then(value::as_tuple) {
            out.extend_from_slice(inner);
            return;
        }
    }
    if crate::modules::types::is_union(item) {
        if let Some(inner) = value::instance_attr(item, "__args__").and_then(value::as_tuple) {
            out.extend_from_slice(inner);
            return;
        }
    }
    out.push(item);
}

/// `Union[...]`: flatten nested unions, drop duplicates and collapse to the
/// single member like CPython 3.14.
///
/// Multi-member results are native `types.UnionType` values (`int | str`),
/// which is what CPython 3.14 produces since `typing.Union` and
/// `types.UnionType` were unified; the instance also reports the `Union` class
/// as `__origin__` and its collected `__parameters__`.
fn union_alias(origin: i64, index: i64) -> i64 {
    let args = subscript_args(index);
    let input_roots = heap::root_values(&args);
    let mut members: Vec<i64> = Vec::new();
    for item in args {
        flatten_union_member(item, origin, &mut members);
    }
    let mut unique: Vec<i64> = Vec::with_capacity(members.len());
    for member in members {
        // `None` and `NoneType` name the same union member.
        let candidate = if member == NONE { none_type() } else { member };
        let duplicate = unique.iter().any(|existing| {
            let existing = if *existing == NONE {
                none_type()
            } else {
                *existing
            };
            same_member(existing, candidate)
        });
        if !duplicate {
            unique.push(member);
        }
    }
    let result = match unique.len() {
        0 => type_error("Cannot take a Union of no types."),
        1 => {
            if unique[0] == NONE {
                none_type()
            } else {
                unique[0]
            }
        }
        _ => {
            let member_roots = heap::root_values(&unique);
            let union = crate::modules::types::union_new(&unique);
            let union_roots = heap::root_values(&[union]);
            if union != NONE && !exc::pending() {
                if let Some(arguments) = value::instance_attr(union, "__args__") {
                    value::instance_setattr(union, "__origin__".to_string(), origin);
                    let parameters = collect_type_vars(arguments);
                    value::instance_setattr(union, "__parameters__".to_string(), parameters);
                }
            }
            heap::release_roots(union_roots);
            heap::release_roots(member_roots);
            union
        }
    };
    heap::release_roots(input_roots);
    result
}

/// `Optional[...]`: `Union[T, NoneType]`.
fn optional_alias(index: i64) -> i64 {
    let args = subscript_args(index);
    if args.len() != 1 {
        return type_error("typing.Optional requires a single type.");
    }
    let members = value::tuple_new(vec![args[0], NONE]);
    let roots = heap::root_values(&[members]);
    let result = union_alias(placeholder_class("Union"), members);
    heap::release_roots(roots);
    result
}

/// `Annotated[...]`: a `_GenericAlias` whose `__origin__` is the annotated
/// type, `__args__` the one-element type tuple and `__metadata__` the
/// annotation values.
///
/// Nested `Annotated` forms flatten their metadata into the outer alias
/// (`Annotated[Annotated[int, "a"], "b"]` reports `("a", "b")`), matching
/// CPython.
fn annotated_alias(index: i64) -> i64 {
    let args = subscript_args(index);
    if args.len() < 2 {
        return type_error(
            "Annotated[...] should be used with at least two arguments (a type and an annotation).",
        );
    }
    let input_roots = heap::root_values(&args);
    let mut base = args[0];
    let mut metadata: Vec<i64> = Vec::new();
    if let Some(inner) = annotated_metadata(base) {
        metadata.extend_from_slice(inner);
        base = value::instance_attr(base, "__origin__").unwrap_or(base);
    }
    metadata.extend_from_slice(&args[1..]);
    let class = cached_class("_GenericAlias");
    let inner = value::tuple_new(vec![base]);
    let inner_roots = heap::root_values(&[class, inner]);
    let meta = value::tuple_new(metadata);
    let meta_roots = heap::root_values(&[meta]);
    let parameters = collect_type_vars(inner);
    let parameter_roots = heap::root_values(&[parameters]);
    let instance = value::instance_new(class);
    let name = value::str_alloc("Annotated".to_string());
    let name_roots = heap::root_values(&[name]);
    value::instance_setattr(instance, "__origin__".to_string(), base);
    value::instance_setattr(instance, "__args__".to_string(), inner);
    value::instance_setattr(instance, "__metadata__".to_string(), meta);
    value::instance_setattr(instance, "__parameters__".to_string(), parameters);
    value::instance_setattr(instance, "_name".to_string(), name);
    heap::release_roots(name_roots);
    heap::release_roots(parameter_roots);
    heap::release_roots(meta_roots);
    heap::release_roots(inner_roots);
    heap::release_roots(input_roots);
    instance
}

/// The origin of a `typing._GenericAlias` value (`C` in `C[int]`), or `None`
/// for every other value.
///
/// Class creation uses it so a specialized base keeps its origin, like
/// CPython's `class D(C[int])`.
pub(crate) fn generic_alias_origin(v: i64) -> Option<i64> {
    // Read the instance class before touching the cache: this helper runs
    // while `_GenericAlias` itself is being constructed, and looking the
    // cached class up unconditionally would recurse into class creation.
    let class = value::instance_class_value(v)?;
    if class != cached_class("_GenericAlias") {
        return None;
    }
    // A user generic alias (`C[int]`, `list[int]`) and `Generic[T]` stay
    // intact as class bases so class creation runs their `__mro_entries__`
    // hook and records `__orig_bases__`, like CPython. The typing container
    // spellings (`typing.List[int]`) keep collapsing here; their origin is
    // exactly what `__bases__` stores.
    let name = value::instance_attr(v, "_name").and_then(value::as_str);
    if name.is_none() || name == Some("Generic") {
        return None;
    }
    value::instance_attr(v, "__origin__")
}

/// `typing._collect_type_vars`/`_collect_parameters`: flat collection of
/// `TypeVar`/`ParamSpec`/`TypeVarTuple` members, recursing into tuples and
/// lists.
fn collect_type_vars(value_arg: i64) -> i64 {
    let mut collected: Vec<i64> = Vec::new();
    collect_type_vars_into(value_arg, &mut collected, 0);
    value::tuple_new(collected)
}

fn collect_type_vars_into(value_arg: i64, collected: &mut Vec<i64>, depth: usize) {
    if depth > 32 {
        return;
    }
    if let Some(items) = value::as_tuple(value_arg) {
        for item in items {
            collect_type_vars_into(*item, collected, depth + 1);
        }
        return;
    }
    if let Some(items) = value::as_list(value_arg) {
        for item in items {
            collect_type_vars_into(*item, collected, depth + 1);
        }
        return;
    }
    // A parameterized alias contributes the free variables of its arguments
    // (`list[T]` reports `(T,)`); a union contributes those of every member
    // (`list[T] | list[S]` reports `(T, S)`).
    if let Some(class) = value::instance_class_value(value_arg) {
        let is_alias = class == cached_class("_GenericAlias")
            || value::class_display_name(class) == Some("_ConcatenateGenericAlias");
        if is_alias || crate::modules::types::is_union(value_arg) {
            if let Some(args) = value::instance_attr(value_arg, "__args__") {
                collect_type_vars_into(args, collected, depth + 1);
            }
            return;
        }
    }
    let class = value::instance_class_value(value_arg);
    if (class == Some(typevar_like_class("ParamSpec"))
        || class == Some(typevar_like_class("TypeVarTuple"))
        || class == Some(typevar_class()))
        && !collected.contains(&value_arg)
    {
        collected.push(value_arg);
    }
}

/// `typing.get_args(tp)`: the alias arguments when the value carries
/// `__args__`, otherwise an empty tuple.
///
/// `Annotated[...]` reports `(type, *metadata)` and a native `A | B` union
/// reports `NoneType` where its stored argument list holds `None`, both
/// matching CPython 3.14. A `TypeVar` carries no `__args__`, so it reports the
/// empty tuple like CPython.
fn alias_args(value_arg: i64) -> i64 {
    if let Some(metadata) = annotated_metadata(value_arg) {
        let origin = value::instance_attr(value_arg, "__origin__").unwrap_or(NONE);
        let mut items = Vec::with_capacity(metadata.len() + 1);
        items.push(origin);
        items.extend_from_slice(metadata);
        let roots = heap::root_values(&items);
        let result = value::tuple_new(items);
        heap::release_roots(roots);
        return result;
    }
    if crate::modules::types::is_union(value_arg) {
        if let Some(args) = value::instance_attr(value_arg, "__args__") {
            if let Some(items) = value::as_tuple(args) {
                let mut normalized: Vec<i64> = items.to_vec();
                let mut changed = false;
                for item in &mut normalized {
                    if *item == NONE {
                        *item = none_type();
                        changed = true;
                    }
                }
                if changed {
                    let roots = heap::root_values(&normalized);
                    let result = value::tuple_new(normalized);
                    heap::release_roots(roots);
                    return result;
                }
                return args;
            }
        }
    }
    if let Some(args) = value::instance_attr(value_arg, "__args__") {
        if value::as_tuple(args).is_some() {
            return args;
        }
    }
    value::tuple_new(Vec::new())
}

/// `typing.get_origin(tp)`: the alias origin, otherwise `None`.
///
/// An `Annotated` alias reports the canonical `Annotated` class, and a native
/// `A | B` union reports the canonical `Union` class, like CPython 3.14's
/// unified `typing.Union`/`types.UnionType`.
fn alias_origin(value_arg: i64) -> i64 {
    if annotated_metadata(value_arg).is_some() {
        return placeholder_class("Annotated");
    }
    if crate::modules::types::is_union(value_arg) {
        return placeholder_class("Union");
    }
    if let Some(origin) = value::instance_attr(value_arg, "__origin__") {
        return origin;
    }
    // Bare parameterized aliases report their real origin (`get_origin(List)
    // is list`, `get_origin(Tuple) is tuple`, `get_origin(Callable) is
    // collections.abc.Callable`), while `get_origin(Generic) is Generic`.
    if value::as_class(value_arg).is_some() {
        if let Some(name) = value::class_display_name(value_arg) {
            if CLASSES.contains(&name) && placeholder_class(name) == value_arg {
                if name == "Generic" {
                    return value_arg;
                }
                if let Some(origin) = typing_alias_origin(name) {
                    return origin;
                }
            }
        }
    }
    NONE
}

/// `typing._deprecation_warning_for_no_type_params_passed(funcname)`.
fn no_type_params(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut name = args.first().copied();
    let mut stacklevel = None;
    for (keyword, value) in keywords {
        let value = *value;
        match keyword.as_str() {
            "funcname" | "name" => name = Some(value),
            "stacklevel" => match value::as_integer(value) {
                Some(level) => stacklevel = Some(level),
                None => return type_error("stacklevel must be an int"),
            },
            other => {
                return type_error(&format!(
                    "_deprecation_warning_for_no_type_params_passed() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    let Some(name_value) = name else {
        return type_error(
            "_deprecation_warning_for_no_type_params_passed() missing required argument 'funcname'",
        );
    };
    let Some(name) = value::as_str(name_value) else {
        return type_error(
            "_deprecation_warning_for_no_type_params_passed() argument 'funcname' must be a string",
        );
    };
    // The location is not observable without a frame stack; keep the
    // parameter validated but document that only one call site exists.
    let _ = stacklevel;
    let name_repr = format!("'{}'", name.replace('\\', "\\\\").replace('\'', "\\'"));
    let message = format!(
        "Failing to pass a value to the 'type_params' parameter \
         of {name_repr} is deprecated, as it leads to incorrect behaviour \
         when calling {name} on a stringified annotation \
         that references a PEP 695 type parameter. \
         It will be disallowed in Python 3.15."
    );
    crate::modules::warnings::warn_category(&message, DEPRECATION_WARNING)
}

/// `typing.evaluate_forward_ref(forward_ref, *, globals, locals, ...)`.
///
/// `owner`, `type_params` and `_recursive_guard` are accepted for signature
/// compatibility; without a runtime compiler they do not affect evaluation.
fn evaluate_forward_ref(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > 1 {
        return type_error(
            "evaluate_forward_ref() takes 1 positional argument but more were given",
        );
    }
    let mut forward_ref = args.first().copied();
    let mut globals = NONE;
    let mut locals = NONE;
    let mut format = NONE;
    for (keyword, value) in keywords {
        let value = *value;
        match keyword.as_str() {
            "forward_ref" => forward_ref = Some(value),
            "globals" => globals = value,
            "locals" => locals = value,
            "type_params" | "owner" | "_recursive_guard" => {}
            "format" => format = value,
            other => {
                return type_error(&format!(
                    "evaluate_forward_ref() got an unexpected keyword argument '{other}'"
                ))
            }
        }
    }
    for (name, value) in [("globals", globals), ("locals", locals)] {
        if value != NONE && value::as_dict(value).is_none() {
            return type_error(&format!(
                "evaluate_forward_ref() argument '{name}' must be a dict or None"
            ));
        }
    }
    let Some(forward_ref) = forward_ref else {
        return type_error("evaluate_forward_ref() missing required argument 'forward_ref'");
    };
    let Some(text) = forward_ref_text(forward_ref) else {
        return type_error(
            "evaluate_forward_ref() argument 'forward_ref' must be a ForwardRef instance",
        );
    };
    // `annotationlib.Format.STRING` is the IntEnum member with value 4.
    if value::as_integer(format) == Some(4) {
        return value::str_alloc(text.to_string());
    }
    let resolved = match resolve_name(&text, globals, locals) {
        Ok(value) => value,
        Err(error) => return error,
    };
    match resolved {
        Some(value) => value,
        None => exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            &format!(
                "typing.evaluate_forward_ref() cannot evaluate the forward reference {text:?} in Hydro: \
                 only plain (dotted) names supported by the runtime can be resolved"
            ),
        ),
    }
}

/// Reads the textual argument of a `ForwardRef`-shaped value.
fn forward_ref_text(value: i64) -> Option<&'static str> {
    if value::instance_class_value(value).is_none() {
        return None;
    }
    for attribute in ["__forward_arg__", "__arg__"] {
        if let Some(argument) = value::instance_attr(value, attribute) {
            if argument != NONE {
                return value::as_str(argument);
            }
        }
    }
    None
}

/// Resolves a plain or dotted name through `locals`, then `globals`.
///
/// `Ok(None)` means the spelling is not statically resolvable (the caller
/// reports the tagged `NotImplementedError`), while `Err` carries a raised
/// Python exception such as `NameError`.
fn resolve_name(text: &str, globals: i64, locals: i64) -> Result<Option<i64>, i64> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.is_empty() || parts.iter().any(|part| !is_identifier(part)) {
        return Ok(None);
    }
    let mut current = match lookup_name(parts[0], locals).or_else(|| lookup_name(parts[0], globals))
    {
        Some(value) => value,
        None => {
            return Err(exc::raise_with_message(
                NAME_ERROR,
                &format!("name '{}' is not defined", parts[0]),
            ))
        }
    };
    for part in &parts[1..] {
        current = methods::getattr(current, part.as_ptr(), part.len());
        if exc::pending() {
            return Err(current);
        }
    }
    Ok(Some(current))
}

fn lookup_name(name: &str, namespace: i64) -> Option<i64> {
    let entries = value::as_dict(namespace)?;
    let key = value::str_alloc(name.to_string());
    let position = container::dict_find(entries, key)?;
    Some(entries[position].1)
}

/// ASCII identifier check for annotation names (Unicode identifiers are
/// resolved by the frontend, not this fallback helper).
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '_' || first.is_ascii_alphabetic()) {
        return false;
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    constant: Some(|name| Some(constant(name))),
    getattr: Some(|name| class_value("typing", name)),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
