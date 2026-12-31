//! `abc`: abstract base classes (PEP 3119) on top of Hydro's class model.
//!
//! [`ABCMeta`] is a real class whose base is the cached native `type` class, so
//! `class Number(metaclass=ABCMeta)`, `class Meta(ABCMeta)` and
//! `class Point(ABC)` all create classes the ordinary class machinery can use
//! (`__mro__`, `super()`, `isinstance`/`issubclass` through the base chain).
//!
//! The metaclass implements the two hooks the runtime can honour truthfully:
//!
//! * `register(subclass)` records a virtual-subclass edge. The edge is
//!   consulted by the builtin `isinstance`/`issubclass` paths, so a
//!   registration really changes later checks. Registering a real subclass is
//!   a no-op that returns it; a duplicate registration is idempotent; class
//!   values, the runtime's native type spellings (`int`, `float`, …) and
//!   extension class handles (NumPy's scalar types, which reach Hydro as
//!   opaque C handles) are all accepted. Nothing is recorded when the target
//!   is not a class, so `register` never reports a success that has no
//!   effect. Every native `collections.abc` class is an `ABCMeta` instance, so
//!   `Mapping.register` resolves here through the ordinary metaclass lookup and
//!   records into the same registry.
//! * an ABC's `__subclasshook__(subclass)` is consulted by the builtin
//!   `isinstance`/`issubclass` paths before the real and registered edges, so
//!   a structural hook decides exactly as in CPython (including for the class
//!   itself, and a definite `False` overrides a registration). A hook that
//!   returns `NotImplemented` falls through to the default inheritance checks.
//! * `__instancecheck__`/`__subclasscheck__` delegate to the same checks, and
//!   `__abstractmethods__` reports the abstract names computed from the class
//!   namespace and the MRO.
//! * constructing an instance whose effective abstract methods are non-empty
//!   raises CPython's `TypeError` before allocation. The shared class-call hook
//!   in `core::methods` runs [`check_instantiable`] for both the positional and
//!   the keyword constructor paths, so overriding every abstract name makes the
//!   class constructible again and a partial override stays rejected.
//!
//! What is deliberately not emulated, because the runtime cannot enforce it:
//!
//! * metaclass `__instancecheck__` overrides written in Python are not called
//!   by the `isinstance` builtin (the ABC structural hook, real inheritance
//!   and registered edges are consulted).
//!
//! The registry lives in the process-wide globals side store under
//! `\0hydro.registry`, which roots every registered class for the rest of the
//! heap generation and is cleared by `hydro_runtime_init`. A registration is
//! therefore visible to every thread, matching the process-wide scope of the
//! runtime's module globals; class objects themselves are shared by the heap.

use std::sync::atomic::{AtomicUsize, Ordering};

use hydro_ir::{Builtin, MethodKind};

use super::ModuleDef;
use super::*;
mod specs;
use specs::function_spec;

use crate::builtins;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, TYPE_ERROR};
use crate::heap;
use crate::ops;
use crate::value::{self, DescriptorKind, FunctionBody, NONE};

/// Cached `ABCMeta` class.
const METACLASS_KEY: &str = "abc.ABCMeta";
/// Cached `ABC` helper class.
const ABC_KEY: &str = "abc.ABC";
/// Flat `[abc, subclass, abc, subclass, …]` list of virtual-subclass edges.
const VIRTUAL_KEY: &str = "abc.virtual";
/// Function values marked by `abstractmethod`.
const ABSTRACT_KEY: &str = "abc.abstract";
/// Abstract names deleted from a class namespace.
///
/// CPython stores `__abstractmethods__` when the class is created, so deleting
/// an abstract method does not change the set until `update_abstractmethods`
/// recomputes it. `[class, name, class, name, …]` keeps that observable state
/// for the live computation the runtime performs instead.
const DELETED_KEY: &str = "abc.abstract_deleted";
/// `get_cache_token()` counter, bumped whenever a registration is recorded.
const TOKEN_KEY: &str = "abc.token";

/// Number of recorded virtual edges across the whole process.
///
/// `isinstance`/`issubclass` consult it before touching the registry, so the
/// common case (no registrations) costs one relaxed load and no hash lookup.
static VIRTUAL_EDGES: AtomicUsize = AtomicUsize::new(0);

/// Materialises the module constant `name`.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "ABCMeta" => metaclass_class(),
        "ABC" => abc_class(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'abc' has no attribute '{name}'"),
        ),
    }
}

/// Dispatches a native `abc` function. Arity is enforced by the central spec.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "abstractmethod" => abstractmethod(args),
        "get_cache_token" => ops::int_result(cache_token()),
        // CPython recomputes `__abstractmethods__` here; the read path derives
        // the same set from the live namespace, so only the bookkeeping for a
        // deleted abstract method (which the stored set keeps until now) has
        // to be dropped.
        "update_abstractmethods" => update_abstract_methods(args),
        "ABCMeta.__subclasshook__" => value::NOT_IMPLEMENTED,
        "ABCMeta.__subclasses__" => subclasses(args),
        "abstractclassmethod" => abstract_descriptor(DescriptorKind::Classmethod, args),
        "abstractstaticmethod" => abstract_descriptor(DescriptorKind::Staticmethod, args),
        "abstractproperty" => abstract_property(args),
        "ABCMeta.register" => register(args),
        "ABCMeta.__instancecheck__" => instance_check(args),
        "ABCMeta.__subclasscheck__" => subclass_check(args),
        "ABCMeta.__abstractmethods__" => abstract_methods_getter(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'abc' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant: Some(|name| Some(constant(name))),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

// -------------------------------------------------------------------------
// Virtual-subclass registry (read by the builtin isinstance/issubclass)
// -------------------------------------------------------------------------

thread_local! {
    /// Nesting depth of `__subclasshook__`/`__subclasses__` evaluation. A hook
    /// that re-enters `issubclass` for the same ancestors must fall through to
    /// the default answer instead of recursing without bound. Thread-local so
    /// a hook running on one thread cannot suppress another thread's checks.
    static SUBCLASS_HOOK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `subclass` is a virtual subclass of `ancestor`.
///
/// Mirrors `ABCMeta.__subclasscheck__`: the ABC's `__subclasshook__` decides
/// first (so the hook is consulted even for the class itself, and a definite
/// answer wins over registration), then registered edges, then the
/// `__subclasses__` fallback. Both arguments must be classes — Hydro class
/// values or extension class handles; native type spellings are handled by
/// [`is_virtual_instance`].
pub(crate) fn is_virtual_subclass(subclass: i64, ancestor: i64) -> bool {
    if !class_subclass_operand(subclass) || value::as_class(ancestor).is_none() {
        return false;
    }
    if let Some(answer) = subclasshook_answer(subclass, ancestor) {
        return answer;
    }
    is_virtual_subclass_after_hook(subclass, ancestor)
}

/// [`is_virtual_subclass`] after the ABC hook has already been consulted (or
/// returned `NotImplemented`): registered edges, then `__subclasses__`.
pub(crate) fn is_virtual_subclass_after_hook(subclass: i64, ancestor: i64) -> bool {
    if !class_subclass_operand(subclass) || value::as_class(ancestor).is_none() {
        return false;
    }
    if VIRTUAL_EDGES.load(Ordering::Relaxed) != 0
        && registered_targets(ancestor)
            .iter()
            .any(|&target| edge_matches_subclass(subclass, target))
        {
            return true;
        }
    subclasses_subclass(subclass, ancestor)
}

/// Whether `v` can name a subclass operand (a Hydro or extension class).
fn class_subclass_operand(v: i64) -> bool {
    value::as_class(v).is_some() || extension_class_target(v).is_some()
}

/// `ABCMeta.__subclasscheck__`'s first step: an ABC's
/// `__subclasshook__(subclass)` decides when it returns something other than
/// `NotImplemented`.
///
/// Returns `None` when `ancestor` is not an `ABCMeta` class, when it inherits
/// the default hook (which answers `NotImplemented`), or when the hook returns
/// `NotImplemented`. CPython reads the hook through the descriptor protocol
/// (`cls.__subclasshook__(subclass)`), which binds a classmethod to the ABC,
/// passes the subclass to a plain function, and leaves a staticmethod unbound;
/// [`crate::core::methods::getattr`] performs that same binding. A hook that
/// raises leaves its exception pending so the caller propagates it.
pub(crate) fn subclasshook_answer(subclass: i64, ancestor: i64) -> Option<bool> {
    if !is_abc_class(ancestor) || exc::pending() {
        return None;
    }
    // The default hook inherited from `object`/`ABCMeta` answers
    // `NotImplemented`, so only a definition reachable from the class or its
    // metaclass can change the answer. Avoiding the attribute read in the
    // common case keeps `isinstance`/`issubclass` fast for plain ABCs.
    if value::class_lookup(ancestor, "__subclasshook__").is_none()
        && value::class_lookup(value::class_metaclass(ancestor), "__subclasshook__").is_none()
    {
        return None;
    }
    if SUBCLASS_HOOK_DEPTH.with(|depth| depth.get()) != 0 {
        return None;
    }
    let hook = crate::core::methods::getattr(
        ancestor,
        b"__subclasshook__".as_ptr(),
        "__subclasshook__".len(),
    );
    if exc::pending() {
        return None;
    }
    let args = [subclass];
    SUBCLASS_HOOK_DEPTH.with(|depth| depth.set(1));
    let result = builtins::call(hook, 1, args.as_ptr());
    SUBCLASS_HOOK_DEPTH.with(|depth| depth.set(0));
    if exc::pending() {
        return None;
    }
    if result == value::NOT_IMPLEMENTED {
        None
    } else {
        Some(value::truthy(result))
    }
}

/// `_abc_subclasscheck`'s last step: a subclass of any direct subclass counts,
/// reached only after the hook answered `NotImplemented` and the registry
/// missed. The class's `__subclasses__` is called (so an override that raises
/// propagates) and must return a list.
fn subclasses_subclass(subclass: i64, ancestor: i64) -> bool {
    if !is_abc_class(ancestor) || exc::pending() {
        return false;
    }
    if value::class_lookup(ancestor, "__subclasses__").is_none() {
        return false;
    }
    if SUBCLASS_HOOK_DEPTH.with(|depth| depth.get()) != 0 {
        return false;
    }
    let hook = crate::core::methods::getattr(
        ancestor,
        b"__subclasses__".as_ptr(),
        "__subclasses__".len(),
    );
    if exc::pending() {
        return false;
    }
    SUBCLASS_HOOK_DEPTH.with(|depth| depth.set(1));
    let list = builtins::call(hook, 0, std::ptr::null());
    SUBCLASS_HOOK_DEPTH.with(|depth| depth.set(0));
    if exc::pending() {
        return false;
    }
    let Some(classes) = value::as_list(list) else {
        exc::raise_with_message(TYPE_ERROR, "__subclasses__() must return a list");
        return false;
    };
    for &candidate in classes {
        if builtins::issubclass(subclass, candidate) == value::TRUE {
            return true;
        }
        if exc::pending() {
            return false;
        }
    }
    false
}

/// `type.__subclasses__()` (and `object.__subclasses__`'s default): the live
/// classes whose direct bases include `class`.
///
/// The runtime keeps no reverse subclass index; every live class object is a
/// registered heap cell, so the collector's registry answers the query. This
/// is the primitive the pure-Python `_py_abc.ABCMeta.__subclasscheck__`
/// depends on when it walks `cls.__subclasses__()` to find registered
/// subclasses transitively. Classes are weakly reachable here (a subclass is
/// not kept alive merely by naming its base), matching the rest of the
/// runtime's class model.
fn subclasses(args: &[i64]) -> i64 {
    let Some(&class) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "descriptor '__subclasses__' of 'type' object needs an argument",
        );
    };
    if value::as_class(class).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "descriptor '__subclasses__' for 'type' objects doesn't apply to a \
             non-type object",
        );
    }
    let mut found: Vec<i64> = Vec::new();
    for candidate in heap::live_object_values() {
        if candidate == class {
            continue;
        }
        let Some(state) = value::as_class(candidate) else {
            continue;
        };
        if state.bases.contains(&class) {
            found.push(candidate);
        }
    }
    let roots = heap::root_values(&found);
    let list = value::list_new(found);
    heap::release_roots(roots);
    list
}

/// Whether `value` is an instance of `ancestor` through a registered edge.
///
/// Class values are never instances here (their `isinstance` relation is the
/// metaclass one, handled by the ordinary builtin path). Every other value is
/// tested by its real class and, for native scalars registered through their
/// builtin spelling (`Number.register(int)`), by its static type name.
/// Extension handles are tested with `PyObject_IsInstance`, so a registered C
/// base class covers the extension's own subclasses.
pub(crate) fn is_virtual_instance(value: i64, ancestor: i64) -> bool {
    if value::as_class(ancestor).is_none() || value::as_class(value).is_some() {
        return false;
    }
    let class = value::type_class(value);
    // Native scalars report their builtin spelling, which names the cached
    // native class the ABC registry stores; resolve it before matching edges.
    let class = value::builtin_type_class(class).unwrap_or(class);
    // The ABC hook decides before any real or registered edge; a definite
    // `False` from it vetoes a registration, matching `__subclasscheck__`.
    if value::as_class(class).is_some() {
        if let Some(answer) = subclasshook_answer(class, ancestor) {
            return answer;
        }
        if is_virtual_subclass_after_hook(class, ancestor) {
            return true;
        }
    }
    if VIRTUAL_EDGES.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let targets = registered_targets(ancestor);
    if targets.is_empty() {
        return false;
    }
    let actual = value::type_name(value);
    targets.iter().any(|&target| match native_type_target(target) {
        Some(name) => actual == name || (actual == "bool" && name == "int"),
        None => edge_matches_instance(value, target),
    })
}

/// Every class registered with `ancestor` or with an ABC that counts for it
/// ([`registered_under`]).
///
/// Most classes a program checks against have none, yet each check asked every
/// recorded edge. The list is memoised per thread under the same conditions as
/// [`registered_under`]; the classes in it are kept alive by the edge list.
fn registered_targets(ancestor: i64) -> std::rc::Rc<[i64]> {
    const SLOTS: usize = 64;
    struct Slot {
        ancestor: i64,
        epoch: u64,
        edges: usize,
        targets: std::rc::Rc<[i64]>,
    }
    thread_local! {
        static CACHE: std::cell::RefCell<[Option<Slot>; SLOTS]> =
            const { std::cell::RefCell::new([const { None }; SLOTS]) };
    }
    let epoch = value::class_epoch();
    let edges = VIRTUAL_EDGES.load(Ordering::Relaxed);
    let index = ((ancestor as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize;
    let hit = CACHE.with(|cache| {
        let cache = cache.borrow();
        let slot = cache[index].as_ref()?;
        (slot.ancestor == ancestor && slot.epoch == epoch && slot.edges == edges)
            .then(|| slot.targets.clone())
    });
    if let Some(targets) = hit {
        return targets;
    }
    let targets: std::rc::Rc<[i64]> = virtual_edges()
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|&&[abc, _]| registered_under(abc, ancestor))
        .map(|&[_, target]| target)
        .collect();
    if value::class_epoch() == epoch {
        CACHE.with(|cache| {
            cache.borrow_mut()[index] = Some(Slot {
                ancestor,
                epoch,
                edges,
                targets: targets.clone(),
            });
        });
    }
    targets
}

/// Whether an edge recorded for `abc` counts for `ancestor`: the edge's ABC
/// is `ancestor`, one of its real subclasses, or one of its *virtual*
/// subclasses.
///
/// The last case makes registration transitive: after `A.register(B)` and
/// `B1.register(C1)` with `B1` a real subclass of `B`, `C1` is a virtual
/// subclass of `A` (CPython reaches it through `A.__subclasses__()`).
///
/// The walk is iterative with a visited list: the same ABC can be reached
/// through several registration paths, and recomputing it recursively made
/// the cost exponential in the number of edges (it hung
/// `collections_abc_classes_and_inheritance_checks`).
fn registered_under(abc: i64, ancestor: i64) -> bool {
    // `isinstance`/`issubclass` against an ABC asks this once per registered
    // edge, and every ask walked the class graph. The answer depends only on
    // the class graph (the class epoch also advances after every collection,
    // so a recycled class address cannot alias) and on the registered edges,
    // which only ever grow, so it is memoised per thread.
    const SLOTS: usize = 512;
    #[derive(Clone, Copy, Default)]
    struct Slot {
        abc: i64,
        ancestor: i64,
        epoch: u64,
        edges: usize,
        answer: bool,
    }
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<Slot>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let epoch = value::class_epoch();
    let edges = VIRTUAL_EDGES.load(Ordering::Relaxed);
    let index = ((abc as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (ancestor as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)) as usize
        >> 7
        & (SLOTS - 1);
    let hit = CACHE.with(|cache| {
        let cache = cache.borrow();
        let slot = cache.get(index)?;
        (slot.epoch == epoch && slot.edges == edges && slot.abc == abc && slot.ancestor == ancestor)
            .then_some(slot.answer)
    });
    if let Some(answer) = hit {
        return answer;
    }
    let answer = registered_under_uncached(abc, ancestor);
    if value::class_epoch() == epoch {
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.is_empty() {
                cache.resize(SLOTS, Slot::default());
            }
            cache[index] = Slot {
                abc,
                ancestor,
                epoch,
                edges,
                answer,
            };
        });
    }
    answer
}

fn registered_under_uncached(abc: i64, ancestor: i64) -> bool {
    let mut pending = vec![abc];
    let mut seen: Vec<i64> = Vec::new();
    while let Some(current) = pending.pop() {
        if seen.contains(&current) {
            continue;
        }
        seen.push(current);
        if current == ancestor || value::is_subclass_of(current, ancestor) {
            return true;
        }
        if VIRTUAL_EDGES.load(Ordering::Relaxed) == 0 {
            continue;
        }
        let Some(edges) = virtual_edges() else {
            continue;
        };
        for &[owner, target] in edges.as_chunks::<2>().0 {
            if !seen.contains(&owner) && edge_matches_subclass(current, target) {
                pending.push(owner);
            }
        }
    }
    false
}

/// The live edge list, if any registration happened.
///
/// A snapshot taken under the list's lock: other threads register edges (and
/// each thread builds its own cached classes that register themselves), so a
/// borrowed view into the backing vector would read freed memory after a push
/// reallocates it.
fn virtual_edges() -> Option<Vec<i64>> {
    let list = globals::registry_get(VIRTUAL_KEY)?;
    value::list_items_mut(list).map(|items| items.clone())
}

/// Whether `v` is recorded as an abstract marker (read under the list lock).
fn abstract_marker_contains(v: i64) -> bool {
    globals::registry_get(ABSTRACT_KEY)
        .and_then(value::list_items_mut)
        .is_some_and(|markers| markers.contains(&v))
}

/// Whether no abstract marker is recorded.
fn abstract_markers_empty() -> bool {
    globals::registry_get(ABSTRACT_KEY)
        .and_then(value::list_items_mut)
        .is_none_or(|markers| markers.is_empty())
}

fn bump_token() {
    let next = cache_token().wrapping_add(1);
    globals::registry_set(TOKEN_KEY, ops::int_result(next));
}

fn cache_token() -> i64 {
    globals::registry_get(TOKEN_KEY)
        .and_then(value::as_integer)
        .unwrap_or(0)
}

/// `ABCMeta.register(cls, subclass)`: records a virtual subclass.
fn register(args: &[i64]) -> i64 {
    let (Some(&abc), Some(&subclass)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "register() takes 2 arguments");
    };
    if value::as_class(abc).is_none() || !is_abc_class(abc) {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "Cannot register a virtual subclass of '{}': it is not an ABC",
                value::type_name_of(abc)
            ),
        );
    }
    let native_target = native_type_target(subclass);
    if native_target.is_none()
        && value::as_class(subclass).is_none()
        && extension_class_target(subclass).is_none()
    {
        return exc::raise_with_message(TYPE_ERROR, "Can only register classes");
    }
    // A builtin type spelling (`Integral.register(int)`, `Real.register(float)`
    // in `numbers.py`) names the cached native class; the edge must store that
    // class so `issubclass(int, Integral)` sees the registration.
    let stored = value::normalize_class_base(subclass);
    // Registering an existing subclass (real, or already registered virtual)
    // changes nothing. CPython uses `issubclass(subclass, cls)`, so a class
    // reached through an earlier registration also short-circuits here.
    if value::as_class(stored).is_some()
        && (value::is_subclass_of(stored, abc) || is_virtual_subclass(stored, abc))
    {
        return subclass;
    }
    // A registration that would close an inheritance cycle is refused, like
    // CPython's `ABCMeta.register` (tested after the subclass case, so
    // `A.register(A)` stays a silent no-op).
    if value::as_class(stored).is_some()
        && (value::is_subclass_of(abc, stored) || is_virtual_subclass(abc, stored))
    {
        return exc::raise_with_message(
            crate::exc::RUNTIME_ERROR,
            "Refusing to create an inheritance cycle",
        );
    }
    if !has_virtual_edge(abc, stored) {
        add_virtual_edge(abc, stored);
    }
    // The decorator form returns the argument unchanged, like CPython.
    subclass
}

/// Native entry point for the `register` method inherited by every ABC.
///
/// `collections.abc` classes are `ABCMeta` instances, so `Mapping.register(X)`
/// resolves to `ABCMeta.register` and reaches [`register`] with
/// `[Mapping, X]`; the private `_collections_abc._abc_register` spelling is
/// answered by the same entry point. Both share the single edge registry above
/// instead of keeping a second one.
pub(crate) fn register_from_method(args: &[i64]) -> i64 {
    register(args)
}

/// Whether `class` was created by `ABCMeta` or a subclass of it.
///
/// The ancestry is checked by name (like the runtime's `Protocol` detection)
/// so a class created against another thread's cached `ABCMeta` object is
/// still recognised: the class cache is thread-local, the class objects are
/// not.
fn is_abc_class(class: i64) -> bool {
    // The `io` base classes are ABCs in CPython, but their cached native
    // classes carry no explicit `ABCMeta` metaclass. `_pyio` registers its
    // pure-Python classes through `io.IOBase.register(...)` (and the other
    // bases), so the runtime treats the whole family as registrable.
    if value::class_display_name(class).is_some_and(|name| name.ends_with("IOBase")) {
        return true;
    }
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE {
        return false;
    }
    value::class_mro(metaclass)
        .iter()
        .any(|&ancestor| value::class_display_name(ancestor) == Some("ABCMeta"))
}

fn has_virtual_edge(abc: i64, subclass: i64) -> bool {
    virtual_edges().is_some_and(|edges| {
        edges
            .as_chunks::<2>()
            .0
            .iter()
            .any(|&[owner, target]| owner == abc && same_target(target, subclass))
    })
}

fn add_virtual_edge(abc: i64, subclass: i64) {
    let list = match globals::registry_get(VIRTUAL_KEY) {
        Some(list) => list,
        None => {
            let list = value::list_new(Vec::new());
            // Rooted by the registry (it installs a thread root) before the
            // first append.
            globals::registry_set(VIRTUAL_KEY, list);
            list
        }
    };
    let roots = heap::root_values(&[abc, subclass]);
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(abc);
        items.push(subclass);
    }
    heap::release_roots(roots);
    VIRTUAL_EDGES.fetch_add(1, Ordering::Relaxed);
    bump_token();
}

/// The builtin spelling of a native type, when `v` is one.
///
/// Hydro represents `int`, `float`, … as builtin function values rather than
/// class objects; registering them records the static type name so
/// `isinstance(1, Number)` works like it does against CPython's `int` class.
fn native_type_target(v: i64) -> Option<&'static str> {
    let function = value::as_function(v)?;
    let FunctionBody::Builtin(builtin) = &function.body else {
        return None;
    };
    match builtin.name() {
        "int" | "float" | "complex" | "bool" | "str" | "bytes" | "bytearray" | "list" | "dict"
        | "tuple" | "set" | "frozenset" | "memoryview" => Some(builtin.name()),
        _ => None,
    }
}

// -------------------------------------------------------------------------
// Extension class targets
// -------------------------------------------------------------------------

/// The extension type object behind `v`, when `v` is an extension class.
///
/// C extensions expose their classes to Hydro as opaque handles: NumPy's
/// scalar types (`numpy.integer`, `numpy.float64`, …) are `PyTypeObject`s that
/// arrive wrapped in [`value::ExtObjectData`]. Only a real type object is a
/// class here: the predicate is the host's `PyType_Check`, so an extension
/// *instance* (whose type is not a metaclass) is still rejected. The check is
/// generic; no module or type name is special-cased.
fn extension_class_target(v: i64) -> Option<*mut crate::capi::ShimObject> {
    let state = value::as_ext_object(v)?;
    crate::capi::object_is_type(state.object).then_some(state.object)
}

/// Whether two extension type pointers name the same type or a real subclass.
fn extension_subclass_of_pointer(
    derived: *mut crate::capi::ShimObject,
    target: *mut crate::capi::ShimObject,
) -> bool {
    derived == target || crate::capi::object_is_subclass(derived, target).unwrap_or(false)
}

/// Whether `subclass` is extension type `target` or derives from it.
///
/// An extension class answers through the extension's own type hierarchy
/// (`PyObject_IsSubclass`). A Hydro class that names an extension type among
/// its bases is handled by walking its linearization, mirroring the builtin
/// `issubclass` path in `builtins.rs`.
fn extension_subclass_of(subclass: i64, target: *mut crate::capi::ShimObject) -> bool {
    if let Some(state) = value::as_ext_object(subclass) {
        return extension_subclass_of_pointer(state.object, target);
    }
    if value::as_class(subclass).is_none() {
        return false;
    }
    value::class_mro(subclass).iter().any(|&ancestor| {
        let Some(base) = value::as_ext_object(ancestor) else {
            return false;
        };
        extension_subclass_of_pointer(base.object, target)
    })
}

/// Whether the extension type `derived` is a registered virtual subclass of
/// the Hydro ABC `ancestor`.
///
/// The C API receives extension classes as raw pointers, so this spelling
/// mirrors [`is_virtual_subclass`] without materialising a Hydro handle.
pub(crate) fn is_virtual_extension_subclass(
    derived: *mut crate::capi::ShimObject,
    ancestor: i64,
) -> bool {
    if VIRTUAL_EDGES.load(Ordering::Relaxed) == 0 || value::as_class(ancestor).is_none() {
        return false;
    }
    if !crate::capi::object_is_type(derived) {
        return false;
    }
    let Some(edges) = virtual_edges() else {
        return false;
    };
    edges.as_chunks::<2>().0.iter().any(|&[abc, target]| {
        registered_under(abc, ancestor)
            && extension_class_target(target)
                .is_some_and(|extension| extension_subclass_of_pointer(derived, extension))
    })
}

/// Whether `value` is an instance of extension type `target`.
///
/// An extension handle answers through `PyObject_IsInstance`, so a registered
/// base type covers the extension's own subclasses (NumPy's `numpy.integer`
/// covers `numpy.int64`). A Hydro value is tested through its class's
/// linearization, which may contain extension bases.
fn extension_instance_of(value: i64, target: *mut crate::capi::ShimObject) -> bool {
    if let Some(state) = value::as_ext_object(value) {
        return crate::capi::object_isinstance(state.object, target).unwrap_or(false);
    }
    extension_subclass_of(value::type_class(value), target)
}

/// Whether the edge target `target` covers the class `subclass`.
fn edge_matches_subclass(subclass: i64, target: i64) -> bool {
    match extension_class_target(target) {
        Some(extension) => extension_subclass_of(subclass, extension),
        None => value::is_subclass_of(subclass, target),
    }
}

/// Whether the edge target `target` covers the non-class value `value`.
fn edge_matches_instance(value: i64, target: i64) -> bool {
    match extension_class_target(target) {
        Some(extension) => extension_instance_of(value, extension),
        None => value::is_subclass_of(value, target),
    }
}

/// Whether two edge targets name the same class.
///
/// A builtin type spelling (`dict`) and the cached native class it names are
/// the same target: the native registrations record the class, while
/// `Mapping.register(dict)` passes the spelling. Extension handles are
/// distinct heap values even when they wrap the same `PyTypeObject`, so a
/// second registration of the same C class must compare the underlying type
/// pointer instead of the handle.
fn same_target(left: i64, right: i64) -> bool {
    let left = value::builtin_type_class(left).unwrap_or(left);
    let right = value::builtin_type_class(right).unwrap_or(right);
    if left == right {
        return true;
    }
    // A native type has two spellings: the builtin function value (`dict`) and
    // its native class object. Registering either must be idempotent.
    if let (Some(left_name), Some(right_name)) = (native_spelling(left), native_spelling(right))
    {
        return left_name == right_name;
    }
    match (value::as_ext_object(left), value::as_ext_object(right)) {
        (Some(left), Some(right)) => left.object == right.object,
        _ => false,
    }
}

/// The builtin type name of either spelling of a native type: the builtin
/// function value or its native class object.
fn native_spelling(v: i64) -> Option<&'static str> {
    if let Some(name) = native_type_target(v) {
        return Some(name);
    }
    let name = value::class_display_name(v)?;
    matches!(
        name,
        "int"
            | "float"
            | "complex"
            | "bool"
            | "str"
            | "bytes"
            | "bytearray"
            | "list"
            | "dict"
            | "tuple"
            | "set"
            | "frozenset"
            | "memoryview"
    )
    .then_some(name)
}

// -------------------------------------------------------------------------
// Abstract-method marking
// -------------------------------------------------------------------------

/// The deprecated `abstractclassmethod`/`abstractstaticmethod` decorators:
/// wrap the callable exactly like `classmethod`/`staticmethod` and mark the
/// wrapped function abstract, so `__abstractmethods__` reports it. The
/// descriptor value also carries `__isabstractmethod__` for the wrappers whose
/// attribute table the runtime exposes.
fn abstract_descriptor(kind: DescriptorKind, args: &[i64]) -> i64 {
    let Some(&function) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "decorator takes exactly one argument");
    };
    mark_abstract(function);
    value::descriptor_new(kind, function, NONE, NONE)
}

/// `abstractproperty(fget=None, fset=None, fdel=None, doc=None)`: CPython's
/// deprecated abstract-property decorator. The property's getter is marked
/// abstract (so the class-level computation sees it) and the descriptor itself
/// reports `__isabstractmethod__`, matching the class attribute on CPython's
/// `abstractproperty` type.
fn abstract_property(args: &[i64]) -> i64 {
    let fget = args.first().copied().unwrap_or(NONE);
    let fset = args.get(1).copied().unwrap_or(NONE);
    let fdel = args.get(2).copied().unwrap_or(NONE);
    if fget != NONE {
        mark_abstract(fget);
    }
    let roots = heap::root_values(&[fget, fset, fdel]);
    let descriptor = value::descriptor_new(DescriptorKind::Property, fget, fset, fdel);
    if let Some(state) = value::as_descriptor(descriptor) {
        state.set_attr(descriptor, "__isabstractmethod__".to_string(), value::TRUE);
    }
    heap::release_roots(roots);
    descriptor
}

/// `abstractmethod(func)`: records the declaration and returns the function
/// unchanged, like CPython's decorator.
fn abstractmethod(args: &[i64]) -> i64 {
    let Some(&function) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "abstractmethod() takes 1 argument");
    };
    if !is_abstract(function) {
        add_abstract(function);
    }
    // CPython's decorator stores `func.__isabstractmethod__ = True` on the
    // object itself. Functions answer from the side registry above; other
    // descriptors (`DynamicClassAttribute`, custom descriptors) take a real
    // attribute assignment, which is what `_PyObject_IsAbstract` reads.
    if value::as_function(function).is_none() {
        let _ = crate::core::methods::setattr(
            function,
            b"__isabstractmethod__".as_ptr(),
            "__isabstractmethod__".len(),
            value::TRUE,
        );
        if exc::pending() {
            return NONE;
        }
    }
    function
}

/// Marks a runtime-native function as abstract.
///
/// Python code spells this as `@abstractmethod`; native methods installed on
/// an `ABCMeta` class (such as `collections.abc.Buffer.__buffer__`) are marked
/// through this entry point so `__abstractmethods__` reports them.
pub(crate) fn mark_abstract(function: i64) {
    if !is_abstract(function) {
        add_abstract(function);
    }
}

fn is_abstract(v: i64) -> bool {
    abstract_marker_contains(v)
}

fn add_abstract(function: i64) {
    let list = match globals::registry_get(ABSTRACT_KEY) {
        Some(list) => list,
        None => {
            let list = value::list_new(Vec::new());
            globals::registry_set(ABSTRACT_KEY, list);
            list
        }
    };
    let roots = heap::root_values(&[function]);
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(function);
    }
    heap::release_roots(roots);
}

/// `update_abstractmethods(cls)`: recomputes `__abstractmethods__` from the
/// live class namespaces and stores the result on the class, like CPython.
///
/// A class that has no `__abstractmethods__` of its own and was not created by
/// `ABCMeta` is left untouched (`test_update_non_abc`): the recomputation only
/// exists to refresh the set the ABC machinery owns. The recomputed set is
/// authoritative until the next call, so deleting or replacing methods without
/// calling this function keeps the previously reported names, exactly like
/// CPython's stored frozenset.
fn update_abstract_methods(args: &[i64]) -> i64 {
    let Some(&class) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "update_abstractmethods() requires a class");
    };
    if value::as_class(class).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "update_abstractmethods() argument must be a class, not '{}'",
                value::type_name_of(class)
            ),
        );
    }
    let has_stored = matches!(
        value::class_own_lookup(class, "__abstractmethods__"),
        Some(value::ClassEntry::Attr(_))
    );
    if !has_stored && !is_abc_class(class) {
        return class;
    }
    // The live walk must not see the previous stored set as an abstract name,
    // and CPython recomputes from the class dictionaries (which no longer
    // contain a deleted name), so drop the deletion bookkeeping first.
    clear_deleted_abstracts(class);
    let Some(names) = effective_abstract_names(class) else {
        return class;
    };
    let names: Vec<i64> = names.into_iter().map(value::str_alloc).collect();
    let names_roots = heap::root_values(&names);
    let set = value::set_new(names);
    let set_roots = heap::root_values(&[set]);
    let _ = value::class_set_attr(class, "__abstractmethods__".to_string(), set);
    heap::release_roots(set_roots);
    heap::release_roots(names_roots);
    class
}

/// `ABCMeta.__abstractmethods__`: the effective abstract names of a class.
///
/// The class namespace is walked from the most derived class outwards and the
/// first definition of a name decides, so overriding an abstract method with a
/// concrete one removes it and re-declaring it abstract keeps it. A stored
/// `__abstractmethods__` (a class created by the pure-Python `_py_abc`
/// metaclass assigns one) is authoritative. Descriptors report abstractness
/// through their own `__isabstractmethod__`, matching CPython's
/// `_PyObject_IsAbstract`.
fn abstract_methods_getter(args: &[i64]) -> i64 {
    let Some(&class) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "__abstractmethods__ requires a class");
    };
    if value::as_class(class).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "__abstractmethods__ requires a class, not '{}'",
                value::type_name_of(class)
            ),
        );
    }
    // Only the class's *own* stored set is authoritative. A base class's set
    // reaches the subclass through the metaclass computation, not through the
    // class linearization, which is why this is `class_own_lookup` and not
    // `class_lookup`.
    if let Some(value::ClassEntry::Attr(stored)) =
        value::class_own_lookup(class, "__abstractmethods__")
    {
        return stored;
    }
    let Some(names) = effective_abstract_names(class) else {
        return NONE;
    };
    let names: Vec<i64> = names.into_iter().map(value::str_alloc).collect();
    let roots = heap::root_values(&names);
    let set = value::set_new(names);
    heap::release_roots(roots);
    set
}

thread_local! {
    /// Nesting depth of [`effective_abstract_names`]. A descriptor whose
    /// `__isabstractmethod__` (or a property accessor's truth test) ends up
    /// asking for `__abstractmethods__` again must not recurse forever.
    static ABSTRACT_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Decrements [`ABSTRACT_DEPTH`] on every exit path, including an unwind.
struct AbstractDepthGuard;

impl Drop for AbstractDepthGuard {
    fn drop(&mut self) {
        ABSTRACT_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// The effective abstract names of `class`, with the most derived definition
/// deciding each name. `None` leaves an exception pending (a descriptor's
/// `__isabstractmethod__` raised).
///
/// Shared by `__abstractmethods__` and [`check_instantiable`], so the reported
/// set and the instantiation rule never disagree.
fn effective_abstract_names(class: i64) -> Option<Vec<String>> {
    const DEPTH_LIMIT: usize = 64;
    if ABSTRACT_DEPTH.with(|depth| depth.get()) >= DEPTH_LIMIT {
        return Some(Vec::new());
    }
    ABSTRACT_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let _depth_guard = AbstractDepthGuard;
    let mut decided: Vec<(String, bool)> = Vec::new();
    for ancestor in value::class_mro(class) {
        for (name, item) in value::class_namespace(ancestor) {
            if decided.iter().any(|(existing, _)| existing == &name) {
                continue;
            }
            let is_abstract = value_is_abstract(item);
            if exc::pending() {
                return None;
            }
            decided.push((name, is_abstract));
        }
    }
    // CPython keeps a deleted abstract name in `__abstractmethods__` until
    // `update_abstractmethods` recomputes it: the stored set was built while
    // the name was still present.
    for name in deleted_abstracts(class) {
        if !decided.iter().any(|(existing, _)| existing == &name) {
            decided.push((name, true));
        }
    }
    Some(
        decided
            .into_iter()
            .filter(|(_, is_abstract)| *is_abstract)
            .map(|(name, _)| name)
            .collect(),
    )
}

/// Rejects an instance whose class still has effective abstract methods.
///
/// This is CPython's `object.__new__` rule: a class carrying a non-empty
/// `__abstractmethods__` cannot be instantiated, and the diagnostic sorts the
/// remaining names and quotes each one. Returns `None` when construction may
/// proceed; otherwise raises `TypeError` and returns `Some(NONE)` for the
/// constructor hook to propagate.
///
/// Only classes created through `ABCMeta` (or a subclass of it) are checked,
/// mirroring the `Py_TPFLAGS_IS_ABSTRACT` flag `_abc_init` sets on those
/// classes. The set read is the same one `Cls.__abstractmethods__` reports,
/// including the `frozenset` a pure-Python metaclass stored.
pub(crate) fn check_instantiable(class: i64) -> Option<i64> {
    // No function has ever been declared abstract and no abstract method was
    // deleted, so no class can report an effective abstract name. This keeps
    // the check off the hot construction path for programs that never use
    // `abc`.
    if abstract_markers_empty()
        && deleted_markers().is_none_or(|markers| markers.is_empty())
    {
        return None;
    }
    if !is_abc_class(class) {
        return None;
    }
    let stored = crate::core::methods::getattr(
        class,
        b"__abstractmethods__".as_ptr(),
        "__abstractmethods__".len(),
    );
    if exc::pending() {
        return Some(NONE);
    }
    let entries = value::as_set(stored)?;
    let mut names: Vec<String> = entries
        .iter()
        .filter_map(|&name| value::as_str(name).map(str::to_string))
        .collect();
    if names.is_empty() {
        return None;
    }
    // CPython joins the sorted names with "', '" and wraps the whole list in
    // single quotes, so a single name reads `'name'` and several read
    // `'a', 'b'`.
    names.sort_unstable();
    let quoted: Vec<String> = names.into_iter().map(|name| format!("'{name}'")).collect();
    let plural = if quoted.len() > 1 { "s" } else { "" };
    Some(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "Can't instantiate abstract class {} without an implementation for \
             abstract method{plural} {}",
            value::class_display_name(class).unwrap_or("type"),
            quoted.join(", "),
        ),
    ))
}

/// Forces the abstract-name computation for an ABC, used by
/// `property.__set_name__` during class creation: CPython's `ABCMeta.__new__`
/// evaluates every namespace descriptor's `__isabstractmethod__` there, so a
/// descriptor whose truth test raises aborts the class statement.
pub(crate) fn materialize_abstract_methods(class: i64) {
    if value::as_class(class).is_none() || !is_abc_class(class) {
        return;
    }
    let _ = abstract_methods_getter(&[class]);
}

/// Whether a class-namespace item is abstract, following CPython's
/// `_PyObject_IsAbstract`: read `__isabstractmethod__` and truth-test it.
///
/// Functions marked by `abstractmethod` report `True` from their getset, a
/// property combines its accessors, and a custom descriptor (`property`,
/// `DynamicClassAttribute`, a user class) computes its own answer, so an error
/// in that computation propagates through the pending exception. A missing
/// attribute is simply "concrete".
fn value_is_abstract(item: i64) -> bool {
    let flag = crate::core::methods::getattr(
        item,
        b"__isabstractmethod__".as_ptr(),
        "__isabstractmethod__".len(),
    );
    if exc::pending() {
        if exc::pending_tag() != ATTRIBUTE_ERROR as i64 {
            return false;
        }
        exc::clear();
        return false;
    }
    crate::core::methods::truth_test(flag)
}

// -------------------------------------------------------------------------
// Deleted abstract methods
// -------------------------------------------------------------------------

fn deleted_markers() -> Option<&'static [i64]> {
    value::as_list(globals::registry_get(DELETED_KEY)?)
}

/// Records that `class`'s abstract `name` is being deleted.
///
/// Called by the class-attribute deletion path before the namespace entry is
/// dropped; the stored `__abstractmethods__` CPython keeps at class creation
/// is approximated by reporting the name until `update_abstractmethods`.
pub(crate) fn note_class_deletion(class: i64, name: &str) {
    if !is_abc_class(class) {
        return;
    }
    let Some(entry) = value::class_lookup(class, name) else {
        return;
    };
    let item = match entry {
        value::ClassEntry::Method(_, function) => function,
        value::ClassEntry::Attr(item) => item,
    };
    if !value_is_abstract(item) {
        // A raising `__isabstractmethod__` must not block the deletion:
        // CPython does not consult the abstract flag from `delattr`.
        if exc::pending() {
            exc::clear();
        }
        return;
    }
    if deleted_abstracts(class).iter().any(|existing| existing == name) {
        return;
    }
    let list = match globals::registry_get(DELETED_KEY) {
        Some(list) => list,
        None => {
            let list = value::list_new(Vec::new());
            globals::registry_set(DELETED_KEY, list);
            list
        }
    };
    let name_value = value::str_alloc(name.to_string());
    let roots = heap::root_values(&[class, name_value]);
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(class);
        items.push(name_value);
    }
    heap::release_roots(roots);
}

/// Abstract names deleted from `class` or an ancestor, still reported until
/// `update_abstractmethods` recomputes the class.
fn deleted_abstracts(class: i64) -> Vec<String> {
    let Some(entries) = deleted_markers() else {
        return Vec::new();
    };
    let mro = value::class_mro(class);
    entries
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|pair| mro.contains(&pair[0]))
        .filter_map(|pair| value::as_str(pair[1]).map(str::to_string))
        .collect()
}

/// Drops the deletion bookkeeping for `class` (`update_abstractmethods`).
fn clear_deleted_abstracts(class: i64) {
    let Some(list) = globals::registry_get(DELETED_KEY) else {
        return;
    };
    let mut kept: Vec<i64> = Vec::new();
    if let Some(entries) = value::as_list(list) {
        for &[owner, name] in entries.as_chunks::<2>().0 {
            if owner != class {
                kept.push(owner);
                kept.push(name);
            }
        }
    }
    let roots = heap::root_values(&kept);
    if let Some(mut items) = value::list_items_mut(list) {
        items.clear();
        items.extend_from_slice(&kept);
    }
    heap::release_roots(roots);
}

// -------------------------------------------------------------------------
// Metaclass hooks
// -------------------------------------------------------------------------

/// `ABCMeta.__instancecheck__(cls, instance)`: the same answer the builtin
/// gives, including real inheritance and virtual registrations.
fn instance_check(args: &[i64]) -> i64 {
    let (Some(&class), Some(&instance)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "__instancecheck__() takes 2 arguments");
    };
    builtins::isinstance(instance, class)
}

/// `ABCMeta.__subclasscheck__(cls, subclass)`.
fn subclass_check(args: &[i64]) -> i64 {
    let (Some(&class), Some(&subclass)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "__subclasscheck__() takes 2 arguments");
    };
    builtins::issubclass(subclass, class)
}

// -------------------------------------------------------------------------
// Class objects
// -------------------------------------------------------------------------

/// Returns (creating on first use) the `ABCMeta` class object.
fn metaclass_class() -> i64 {
    if let Some(cached) = globals::registry_get(METACLASS_KEY) {
        return cached;
    }
    let register = value::native_function_new("abc", "ABCMeta.register", 2);
    let instance_check = value::native_function_new("abc", "ABCMeta.__instancecheck__", 2);
    let subclass_check = value::native_function_new("abc", "ABCMeta.__subclasscheck__", 2);
    let abstract_methods = value::native_function_new("abc", "ABCMeta.__abstractmethods__", 1);
    // As a base the bare `type` builtin denotes the cached native `type` class.
    let type_builtin = value::builtin_function_new(Builtin::Type);
    let roots = heap::root_values(&[
        register,
        instance_check,
        subclass_check,
        abstract_methods,
        type_builtin,
    ]);
    let methods = vec![
        ("register".to_string(), register, MethodKind::Normal),
        (
            "__instancecheck__".to_string(),
            instance_check,
            MethodKind::Normal,
        ),
        (
            "__subclasscheck__".to_string(),
            subclass_check,
            MethodKind::Normal,
        ),
        (
            "__abstractmethods__".to_string(),
            abstract_methods,
            MethodKind::Property,
        ),
    ];
    let class = value::class_new_multi(
        "ABCMeta".to_string(),
        vec![type_builtin],
        NONE,
        methods,
        Vec::new(),
    );
    heap::release_roots(roots);
    if !exc::pending() {
        globals::registry_set(METACLASS_KEY, class);
    }
    class
}

/// Returns (creating on first use) the `ABC` helper class.
fn abc_class() -> i64 {
    if let Some(cached) = globals::registry_get(ABC_KEY) {
        return cached;
    }
    let metaclass = metaclass_class();
    if exc::pending() {
        return NONE;
    }
    // `__slots__ = ()`, as in CPython's helper.
    let slots = value::tuple_new(Vec::new());
    let roots = heap::root_values(&[metaclass, slots]);
    let attrs = vec![("__slots__".to_string(), slots)];
    let class = value::class_new_multi("ABC".to_string(), Vec::new(), metaclass, Vec::new(), attrs);
    heap::release_roots(roots);
    if !exc::pending() {
        globals::registry_set(ABC_KEY, class);
    }
    class
}

#[cfg(test)]
mod tests;
