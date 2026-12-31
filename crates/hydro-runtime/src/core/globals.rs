//! Module-level globals.
//!
//! Hydro compiles each module body straight-line and keeps no Python module
//! object for user modules, so `global`/module-scope names need a side store
//! that survives across functions. The store is process-wide and keyed by
//! `module + "\0" + name`, mirroring CPython's per-module dictionaries: when
//! one thread binds a module global, every other thread sees it, exactly as it
//! would through a shared CPython module object.
//!
//! The collector reads the values straight from the store, whichever thread
//! runs it. A global therefore survives the exit of the thread that stored it,
//! and a replaced or deleted value is released.
//!
//! Module attribute assignments (`module.name = value`) need a per-module
//! shadow of the native spec, which lives in a reserved pseudo-module of the
//! same map (see [`MODULE_ATTR_MODULE`]); [`reset`] clears it with the rest of
//! a program run.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{
    LazyLock, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError,
};

use crate::exc::{self, NAME_ERROR};
use crate::heap;
use crate::value::NONE;

/// Module globals of the whole process.
///
/// CPython module dictionaries are process-wide, and Hydro's `_thread` runs
/// user code concurrently without a GIL, so a thread-local store would make a
/// module invisible to every other thread. `RwLock` keeps reads (the common
/// case: name resolution) parallel while a write serialises.
static GLOBALS: LazyLock<RwLock<GlobalMap>> = LazyLock::new(|| RwLock::new(GlobalMap::default()));

/// Version of the global store, bumped inside the write lock when a binding is
/// added or removed, the store is cleared, or a runtime-registry entry (the
/// cached classes) is rewritten. Caches of registry lookups compare against it.
/// Rebinding an ordinary name only stores into its slot and does not bump it.
static GLOBAL_VERSION: AtomicU64 = AtomicU64::new(1);

/// Current version of the global store (also changes on [`reset`]).
pub(crate) fn version() -> u64 {
    GLOBAL_VERSION.load(Ordering::Acquire)
}

#[inline]
fn bump_version() {
    GLOBAL_VERSION.fetch_add(1, Ordering::Release);
}

/// Store map keyed by `module\0name`, hashed with the cheap identifier hasher
/// (every global read goes through it).
type GlobalMap =
    HashMap<String, &'static GlobalSlot, std::hash::BuildHasherDefault<crate::value::NameHasher>>;

/// Marks a slot whose binding was deleted (or dropped by a reset). `0b111` is
/// not the representation of any tagged value.
pub const SLOT_MISSING: i64 = 0b111;

/// The storage cell of one global binding.
///
/// Slots are leaked and never freed, so a read site may cache a `&'static`
/// reference to one (CPython's `LOAD_GLOBAL` caches the dict entry the same
/// way). Rebinding stores into the slot. `del` stores [`SLOT_MISSING`] and
/// keeps the slot for a later binding of the name; a reset also drops it from
/// the map. A cached reference notices either and falls back to the map.
///
/// Generated code reads `value` and `has_view` through a cached pointer.
#[repr(C)]
pub struct GlobalSlot {
    value: std::sync::atomic::AtomicI64,
    module: Box<str>,
    name: Box<str>,
    /// Whether `module` had a materialised `globals()` view when this slot was
    /// created or when the view was created. Lets the cached read path avoid
    /// the view reconciliation (and its locks/lookups) for modules with no
    /// view, even while other modules use `globals()`.
    has_view: AtomicBool,
    /// The last read that found the store, the view and its baseline equal.
    agreed: AgreedView,
}

/// Remembers that a binding's store value, its entry in the module's
/// `globals()` dict and the synced baseline were all `value`.
///
/// While [`VIEW_SYNC_EPOCH`] still equals `epoch` the baseline is unchanged,
/// so finding `value` in the store and in the dict entry proves agreement
/// again without the registry, baseline and hash lookups of [`view_read`].
/// Written and read only while the heap is thread-local.
struct AgreedView {
    epoch: AtomicU64,
    dict: std::sync::atomic::AtomicI64,
    position: std::sync::atomic::AtomicUsize,
    value: std::sync::atomic::AtomicI64,
}

/// Every slot in [`GLOBALS`], for the collector: a binding is what keeps a
/// global's value alive, so replacing or deleting it releases the old value.
/// A leaf lock; nothing that can reach a safepoint runs while it is held.
static SLOTS: Mutex<Vec<&'static GlobalSlot>> = Mutex::new(Vec::new());

fn lock_slots() -> MutexGuard<'static, Vec<&'static GlobalSlot>> {
    SLOTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Calls `visit` with every bound value of the store.
pub(crate) fn for_each_value(mut visit: impl FnMut(i64)) {
    for value in lock_slots().iter().filter_map(|slot| slot.get()) {
        visit(value);
    }
}

const _: () = assert!(std::mem::offset_of!(GlobalSlot, value) == 0);

/// Offset of the view flag inside a [`GlobalSlot`], read by generated code.
pub const GLOBAL_SLOT_VIEW_OFFSET: usize = std::mem::offset_of!(GlobalSlot, has_view);

impl GlobalSlot {
    fn new(module: &str, name: &str, value: i64) -> &'static GlobalSlot {
        let slot: &'static GlobalSlot = Box::leak(Box::new(GlobalSlot {
            value: std::sync::atomic::AtomicI64::new(value),
            module: module.into(),
            name: name.into(),
            has_view: AtomicBool::new(false),
            agreed: AgreedView {
                epoch: AtomicU64::new(0),
                dict: std::sync::atomic::AtomicI64::new(0),
                position: std::sync::atomic::AtomicUsize::new(0),
                value: std::sync::atomic::AtomicI64::new(SLOT_MISSING),
            },
        }));
        lock_slots().push(slot);
        slot
    }

    /// Whether `module` has a materialised `globals()` view.
    #[inline]
    pub(crate) fn module_has_view(&self) -> bool {
        self.has_view.load(Ordering::Acquire)
    }

    /// The binding's value if it provably still agrees with the module's
    /// `globals()` view, see [`AgreedView`].
    #[inline]
    pub(crate) fn agreed_view_value(&self) -> Option<i64> {
        if heap::is_shared()
            || self.agreed.epoch.load(Ordering::Relaxed) != VIEW_SYNC_EPOCH.load(Ordering::Acquire)
        {
            return None;
        }
        let value = self.agreed.value.load(Ordering::Relaxed);
        let dict = crate::value::dict_data(self.agreed.dict.load(Ordering::Relaxed))?;
        let position = self.agreed.position.load(Ordering::Relaxed);
        (self.value.load(Ordering::Acquire) == value
            && dict.str_entry_at(position, &self.name) == Some(value))
        .then_some(value)
    }

    /// Records the agreement [`Self::agreed_view_value`] checks, if it holds.
    pub(crate) fn remember_view(&self) {
        if heap::is_shared() || !self.module_has_view() {
            return;
        }
        let epoch = VIEW_SYNC_EPOCH.load(Ordering::Acquire);
        let (Some(value), Some(dict)) = (self.get(), registry_get_view(&self.module)) else {
            return;
        };
        let Some(position) = crate::value::dict_data(dict).and_then(|d| d.find_str(&self.name))
        else {
            return;
        };
        if view_entry_value(dict, &self.name) == Some(value)
            && view_synced_get(&self.module, &self.name) == Some(value)
        {
            self.agreed.dict.store(dict, Ordering::Relaxed);
            self.agreed.position.store(position, Ordering::Relaxed);
            self.agreed.value.store(value, Ordering::Relaxed);
            self.agreed.epoch.store(epoch, Ordering::Relaxed);
        }
    }

    /// Marks this slot as belonging to a module with a live `globals()` view.
    #[inline]
    fn mark_view(&self) {
        self.has_view.store(true, Ordering::Release);
    }

    /// Whether this slot belongs to `module`.
    #[inline]
    fn is_for_module(&self, module: &str) -> bool {
        &*self.module == module
    }

    /// The bound value, or `None` once the binding was deleted.
    #[inline]
    pub(crate) fn get(&self) -> Option<i64> {
        let value = self.value.load(Ordering::Acquire);
        (value != SLOT_MISSING).then_some(value)
    }

    /// Whether this slot belongs to `module.name`.
    #[inline]
    pub(crate) fn is_for(&self, module: &[u8], name: &[u8]) -> bool {
        self.name.as_bytes() == name && self.module.as_bytes() == module
    }
}

/// The live slot of `module.name`, if the name is bound.
pub(crate) fn slot(module: &str, name: &str) -> Option<&'static GlobalSlot> {
    let total = module.len() + 1 + name.len();
    if total <= 256 {
        let mut buffer = [0u8; 256];
        buffer[..module.len()].copy_from_slice(module.as_bytes());
        buffer[module.len() + 1..total].copy_from_slice(name.as_bytes());
        // SAFETY: both parts are valid UTF-8 and the separator is NUL.
        let store_key = unsafe { std::str::from_utf8_unchecked(&buffer[..total]) };
        return read_globals().get(store_key).copied();
    }
    read_globals().get(&key(module, name)).copied()
}

/// Values registered as a module's unbound-local sentinel. Closure-cell reads
/// test their content against this set on every access, so it must not cost a
/// formatted key plus a global-store lookup.
static UNBOUND_SENTINELS: LazyLock<RwLock<std::collections::HashSet<i64>>> =
    LazyLock::new(|| RwLock::new(std::collections::HashSet::new()));

/// Whether `value` was registered as an unbound-local sentinel.
const SENTINEL_BIT_WORDS: usize = 64;
static SENTINEL_BITS: [AtomicU64; SENTINEL_BIT_WORDS] =
    [const { AtomicU64::new(0) }; SENTINEL_BIT_WORDS];

fn sentinel_bit_position(value: i64) -> (usize, u64) {
    let mixed = ((value as u64) >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52;
    let bit = (mixed as usize) % (SENTINEL_BIT_WORDS * 64);
    (bit / 64, 1u64 << (bit % 64))
}

fn sentinel_bit_set(value: i64) -> bool {
    let (word, mask) = sentinel_bit_position(value);
    SENTINEL_BITS[word].load(Ordering::Acquire) & mask != 0
}

pub(crate) fn is_unbound_sentinel_value(value: i64) -> bool {
    // Lock-free pre-filter: a closure cell read probes this for every value, and
    // nearly none are sentinels.
    if !sentinel_bit_set(value) {
        return false;
    }
    UNBOUND_SENTINELS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&value)
}

/// Binding insertion order per module.
///
/// CPython module dictionaries preserve the order in which names were first
/// bound, and module-level code can observe it (`globals().items()` drives
/// e.g. the CPython tools' operator tables). The backing `HashMap` has no
/// order, so first insertion is recorded here; reassignment keeps the original
/// position and `del` drops the name. Both maps are always locked GLOBALS
/// first, then ORDER.
static ORDER: LazyLock<RwLock<HashMap<String, Vec<String>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Whether any module attribute override was stored by any thread.
///
/// Attribute resolution runs on every module read and direct module call; the
/// flag keeps the common (no overrides) case to one atomic load instead of a
/// store lookup.
/// Zero without overrides; otherwise [`OVERRIDE_ANY`] plus one bit for each
/// module whose fast paths ask only about themselves. Exported so generated
/// `len` and `math.sqrt` fast paths can test their bit with one inline load.
#[no_mangle]
pub static HYDRO_ATTRIBUTE_OVERRIDES: AtomicU64 = AtomicU64::new(0);

const OVERRIDE_ANY: u64 = 1;
/// Set in [`HYDRO_ATTRIBUTE_OVERRIDES`] once `builtins.name = value` ran.
pub const OVERRIDE_BUILTINS: u64 = 1 << 1;
/// Set in [`HYDRO_ATTRIBUTE_OVERRIDES`] once `math.name = value` ran.
pub const OVERRIDE_MATH: u64 = 1 << 2;

/// The flags an override in `module` sets.
fn override_flags(module: &str) -> u64 {
    OVERRIDE_ANY
        | match module {
            "builtins" => OVERRIDE_BUILTINS,
            "math" => OVERRIDE_MATH,
            _ => 0,
        }
        | module_bit(module)
}

/// One of the flag bits above the fixed ones, chosen by the module's name: an
/// override in one module (asyncio sets some) must not make the calls of every
/// other module search the store. Two modules may share a bit.
fn module_bit(module: &str) -> u64 {
    const FIXED_BITS: u32 = 3;
    let bytes = module.as_bytes();
    let edge = |byte: Option<&u8>| byte.copied().map_or(0, u32::from);
    let mixed = (bytes.len() as u32)
        .wrapping_mul(31)
        .wrapping_add(edge(bytes.first()).wrapping_mul(7))
        .wrapping_add(edge(bytes.last()));
    1 << (FIXED_BITS + mixed % (u64::BITS - FIXED_BITS))
}

/// Whether any module's `globals()` view has been materialised since the last
/// [`reset`].
///
/// Read paths that can consult a specific module's view test
/// [`GlobalSlot::module_has_view`] (cached slot path) or
/// [`module_has_view`] (slow path) instead, so a module with no view never
/// pays a registry lookup or view reconciliation just because another module
/// called `globals()`. This process-wide flag remains the quick gate for
/// paths that only need "no views anywhere".
static GLOBALS_VIEW_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Serialises creation, reconciliation and mutation of `globals()` views
/// together with their [`VIEW_SYNCED`] baselines and the global store.
///
/// Lock order: this lock is always acquired OUTSIDE `GLOBALS`, `ORDER` and
/// `VIEW_SYNCED`; none of those locks is ever held while taking it. It is
/// reentrant per thread because a reconciliation holds it while calling
/// `set`/`remove`, which also synchronise view state.
static VIEW_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static VIEW_LOCK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Runs `f` while holding [`VIEW_LOCK`] at its outermost call on this thread.
///
/// Nested calls only bump a thread-local depth, so the reconciliation helpers
/// reached from a view read or sync cannot deadlock against their own frame;
/// the depth is restored by a drop guard even when `f` panics.
fn with_view_lock<T>(f: impl FnOnce() -> T) -> T {
    struct Frame {
        _mutex: Option<MutexGuard<'static, ()>>,
    }
    impl Drop for Frame {
        fn drop(&mut self) {
            VIEW_LOCK_DEPTH.with(|depth| depth.set(depth.get() - 1));
        }
    }
    let depth = VIEW_LOCK_DEPTH.with(Cell::get);
    let mutex = if depth == 0 {
        let guard = match VIEW_LOCK.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                crate::heap::blocking_enter();
                let guard = VIEW_LOCK
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                crate::heap::blocking_leave();
                guard
            }
        };
        Some(guard)
    } else {
        None
    };
    VIEW_LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let _frame = Frame { _mutex: mutex };
    f()
}

/// Next-value baseline for live `globals()` views.
///
/// A plain dict cannot notify the runtime when a program deletes a key through
/// it. This map records the store value that was last reconciled into each
/// module's view: a store binding missing from the view whose value still
/// matches the baseline was therefore deleted through the dict (and must be
/// dropped from the store), while a store binding without a baseline entry is
/// a pending store update that must be copied into the view.
type SyncedNames = HashMap<String, i64, std::hash::BuildHasherDefault<crate::value::NameHasher>>;
type SyncedModules =
    HashMap<String, SyncedNames, std::hash::BuildHasherDefault<crate::value::NameHasher>>;

static VIEW_SYNCED: LazyLock<RwLock<SyncedModules>> =
    LazyLock::new(|| RwLock::new(SyncedModules::default()));

/// Whether a `globals()` view has been materialised anywhere in the process.
#[inline]
pub(crate) fn view_active() -> bool {
    GLOBALS_VIEW_ACTIVE.load(Ordering::Acquire)
}

/// Whether `module` has a materialised `globals()` view.
///
/// Used by the slow global-read path so a module without a view keeps a plain
/// store read even when another module has called `globals()`. The cached
/// slot path checks [`GlobalSlot::module_has_view`] instead.
pub(crate) fn module_has_view(module: &str) -> bool {
    view_active() && is_user_module(module) && registry_get_view(module).is_some()
}

/// Whether `module` has a user module namespace (not a reserved pseudo-module).
#[inline]
fn is_user_module(module: &str) -> bool {
    !module.is_empty() && !module.starts_with('\0')
}

fn read_view_synced() -> RwLockReadGuard<'static, SyncedModules> {
    VIEW_SYNCED
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Bumped by every writer of [`VIEW_SYNCED`], see [`AgreedView`].
static VIEW_SYNC_EPOCH: AtomicU64 = AtomicU64::new(1);

fn write_view_synced() -> RwLockWriteGuard<'static, SyncedModules> {
    VIEW_SYNC_EPOCH.fetch_add(1, Ordering::AcqRel);
    VIEW_SYNCED
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn view_synced_snapshot(module: &str) -> SyncedNames {
    read_view_synced().get(module).cloned().unwrap_or_default()
}

fn view_synced_get(module: &str, name: &str) -> Option<i64> {
    read_view_synced()
        .get(module)
        .and_then(|names| names.get(name).copied())
}

fn view_synced_set(module: &str, name: &str, value: i64) {
    write_view_synced()
        .entry(module.to_string())
        .or_default()
        .insert(name.to_string(), value);
}

fn view_synced_remove(module: &str, name: &str) {
    let mut synced = write_view_synced();
    let empty = if let Some(names) = synced.get_mut(module) {
        names.remove(name);
        names.is_empty()
    } else {
        false
    };
    if empty {
        synced.remove(module);
    }
}

fn view_synced_replace(module: &str, names: SyncedNames) {
    let mut synced = write_view_synced();
    if names.is_empty() {
        synced.remove(module);
    } else {
        synced.insert(module.to_string(), names);
    }
}

/// User modules seen since the last [`reset`], in first-binding order, and the
/// set of their names for O(1) duplicate checks.
#[derive(Default)]
struct UserModuleNames {
    names: Vec<String>,
    seen: HashSet<String, std::hash::BuildHasherDefault<crate::value::NameHasher>>,
}

/// Values published by the capture-free function cache.
///
/// The cache keeps one first-class function per compiled definition across
/// the process; a forked child inherits it, which lets native pickle resolve a
/// `__main__` function whose module binding was never materialised in the
/// globals store.
pub(crate) fn function_cache_values() -> Vec<i64> {
    entries(REGISTRY_MODULE)
        .into_iter()
        .filter_map(|(name, value)| name.starts_with("\0hydro.fn\0").then_some(value))
        .collect()
}

/// Recorded user-module names.
///
/// The module registry discovers user modules without scanning the global
/// store: every module name is recorded once on its first binding and stays
/// recorded (append-only) until [`reset`]. Names are ordered by first binding
/// here and sorted by the query functions. `set` records a module only after
/// releasing GLOBALS, so this lock never nests inside it.
static USER_MODULES: LazyLock<RwLock<UserModuleNames>> =
    LazyLock::new(|| RwLock::new(UserModuleNames::default()));

/// Number of distinct user-module names recorded in [`USER_MODULES`].
static USER_MODULE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Number of distinct user module names recorded since the last [`reset`].
pub(crate) fn user_module_count() -> usize {
    USER_MODULE_COUNT.load(Ordering::Acquire)
}

/// User-module names appended at indices `start..count`, sorted
/// lexicographically; empty when `start` is past the recorded names.
pub(crate) fn module_names_since(start: usize) -> Vec<String> {
    let user_modules = read_user_modules();
    if start >= user_modules.names.len() {
        return Vec::new();
    }
    let mut names = user_modules.names[start..].to_vec();
    names.sort();
    names
}

/// Reads the store. Poisoning is ignored: the map stays a valid set of tagged
/// values even if a test panics while holding the lock.
fn read_globals() -> RwLockReadGuard<'static, GlobalMap> {
    GLOBALS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Writes the store, ignoring poisoning like [`read_globals`].
fn write_globals() -> RwLockWriteGuard<'static, GlobalMap> {
    GLOBALS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_order() -> RwLockReadGuard<'static, HashMap<String, Vec<String>>> {
    ORDER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_order() -> RwLockWriteGuard<'static, HashMap<String, Vec<String>>> {
    ORDER
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_user_modules() -> RwLockReadGuard<'static, UserModuleNames> {
    USER_MODULES
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Records `module` once as a user module; its name persists until [`reset`].
fn record_user_module(module: &str) {
    if read_user_modules().seen.contains(module) {
        return;
    }
    let mut user_modules = USER_MODULES
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if user_modules.seen.insert(module.to_string()) {
        user_modules.names.push(module.to_string());
        USER_MODULE_COUNT.store(user_modules.names.len(), Ordering::Release);
    }
}

/// Pseudo-module that owns runtime cache entries kept in the globals store.
///
/// The name starts with NUL, which cannot occur in a Python module name or
/// identifier, so [`module_names`] never reports it and no user module can
/// collide with it. Values stored here are rooted and cleared exactly like
/// ordinary module globals, which is what makes [`reset`] invalidate the
/// module-registry caches without a separate ABI entry point.
const REGISTRY_MODULE: &str = "\0hydro.registry";

/// Pseudo-module that owns module attribute overrides.
///
/// A native module's attributes come from the central spec, not from a mutable
/// namespace, so `module.name = value` needs a side table that takes
/// precedence over the spec default. The reserved name starts with NUL for the
/// same reason as [`REGISTRY_MODULE`]: no Python module can collide with it.
const MODULE_ATTR_MODULE: &str = "\0hydro.module.attrs";

/// Builds the store key. The NUL separator cannot occur in a Python
/// identifier, so different `(module, name)` pairs never collide.
fn key(module: &str, name: &str) -> String {
    let mut key = String::with_capacity(module.len() + 1 + name.len());
    key.push_str(module);
    key.push('\0');
    key.push_str(name);
    key
}

/// `module.name = value`: inserts or replaces the global.
pub(crate) fn set(module: &str, name: &str, value: i64) {
    let user_module = is_user_module(module);
    if user_module && view_active() {
        // Updating the view allocates, and a collection only finds the value
        // through its slot once it is stored there.
        let roots = heap::root_values(&[value]);
        with_view_lock(|| set_binding(module, name, value, user_module, true));
        heap::release_roots(roots);
    } else {
        // With no live view anywhere, the store update needs no view lock: a
        // racing view creation snapshots the store under this same lock and
        // copies this binding into both dict and baseline.
        set_binding(module, name, value, user_module, false);
    }
}

/// Performs [`set`] once the caller has decided whether a view lock is held.
fn set_binding(module: &str, name: &str, value: i64, user_module: bool, locked_view: bool) {
    // Keep a materialised `globals()` view in step with module-scope bindings,
    // module attribute assignments and dynamic `globals()[...]` writes. Update
    // the view before the store so a concurrent reader sees the new value in
    // both copies rather than mistaking the store update for a dict deletion.
    let view_dict = if locked_view && user_module && view_active() {
        registry_get_view(module)
    } else {
        None
    };
    if let Some(dict) = view_dict {
        write_view_entry(dict, name, value);
    }
    let store_key = key(module, name);
    // Replacing a binding keeps its module-dict position; a first insertion
    // appends to the module's order (for user modules).
    let is_new = {
        let mut globals = write_globals();
        let is_new = match globals.get(&store_key) {
            Some(slot) => slot.value.swap(value, Ordering::AcqRel) == SLOT_MISSING,
            None => {
                let slot = GlobalSlot::new(module, name, value);
                // A view can be materialised while this `set` was in flight
                // before taking the store lock, so test the store under the
                // same lock that publishes views instead of relying only on
                // the earlier registry lookup. The stack-buffer key keeps
                // this allocation-free on ordinary modules.
                if user_module
                    && view_active()
                    && (view_dict.is_some() || globals_contains_view(&globals, module))
                {
                    slot.mark_view();
                }
                globals.insert(store_key, slot);
                true
            }
        };
        if is_new || module == REGISTRY_MODULE {
            bump_version();
        }
        is_new
    };
    // Reserved pseudo-modules carry runtime caches, not user modules, so they
    // are neither ordered nor recorded as user modules.
    if is_new && user_module {
        write_order()
            .entry(module.to_string())
            .or_default()
            .push(name.to_string());
    }
    if user_module {
        record_user_module(module);
        if view_dict.is_some() {
            view_synced_set(module, name, value);
        }
        // A program assignment must refresh an existing `module.name` override
        // too, so `getattr` cannot keep reporting a stale value.
        if stored_attribute_override(module, name).is_some() {
            set_attribute_override(module, name, value);
        }
    }
    if name == "_\0hydro.unbound" {
        let sentinel_key = format!("unbound.sentinel:{value:x}");
        set(REGISTRY_MODULE, &sentinel_key, value);
        let (word, mask) = sentinel_bit_position(value);
        SENTINEL_BITS[word].fetch_or(mask, Ordering::Release);
        UNBOUND_SENTINELS
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(value);
    }
}

/// Reads `module.name` from the store only, without raising; used by runtime
/// import internals that must not observe view-only bindings. Public reads use
/// [`get`]/[`lookup`], which also consult the cached `globals()` view.
pub(crate) fn try_get(module: &str, name: &str) -> Option<i64> {
    slot(module, name).and_then(GlobalSlot::get)
}

/// Reads `module.name`, consulting the store, the cached `globals()` view
/// (see [`lookup`]) and finally the `builtins` namespace.
///
/// That is CPython's `LOAD_GLOBAL` order: a program that installs `len`
/// through `globals()[...]` or rebinds `builtins.len` must be observed by a
/// later global read. The builtins fallback only runs on a miss, and only for
/// a name the `builtins` module actually exposes; every other name raises
/// CPython's `NameError` (`name '<name>' is not defined`) and returns `None`.
pub(crate) fn get(module: &str, name: &str) -> i64 {
    if let Some(value) = lookup(module, name) {
        return value;
    }
    if let Some(value) = builtin_fallback(name) {
        return value;
    }
    exc::raise_with_message(NAME_ERROR, &format!("name '{name}' is not defined"))
}

/// The `builtins` namespace value of `name`, without raising for a miss.
///
/// A program assignment (`builtins.len = value`) is stored as an attribute
/// override and resolved here first, so dynamic builtin calls see it.
fn builtin_fallback(name: &str) -> Option<i64> {
    let value = crate::modules::module_get_by_name("builtins", name);
    if exc::pending() {
        // The builtins module reports a miss as `AttributeError`; the caller
        // needs its own `NameError`.
        exc::clear();
        return None;
    }
    (value != NONE).then_some(value)
}

/// Forgets every stored global (a fresh program run).
///
/// The map also carries the runtime module-registry caches (see
/// [`REGISTRY_MODULE`]); clearing it therefore invalidates `sys.modules`,
/// `sys.path` and every other cached module value as well. The process-wide
/// GC roots that kept the stored values reachable are dropped with it.
///
/// The store itself cannot be corrupted by a concurrent read or write (it is
/// behind an `RwLock`), but a program must still call this only once at start,
/// before any worker thread runs: the caller clears module state other threads
/// may be using. Threads must never call the runtime reset.
pub(crate) fn reset() {
    for word in &SENTINEL_BITS {
        word.store(0, Ordering::Release);
    }
    UNBOUND_SENTINELS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
    crate::value::forget_cell_empty_marker();
    with_view_lock(|| {
        {
            let mut globals = write_globals();
            for slot in globals.values() {
                slot.value.store(SLOT_MISSING, Ordering::Release);
                slot.has_view.store(false, Ordering::Release);
            }
            globals.clear();
            lock_slots().clear();
            bump_version();
        }
        write_order().clear();
        HYDRO_ATTRIBUTE_OVERRIDES.store(0, Ordering::Release);
        write_view_synced().clear();
        GLOBALS_VIEW_ACTIVE.store(false, Ordering::Release);
    });
    {
        let mut user_modules = USER_MODULES
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        user_modules.names.clear();
        user_modules.seen.clear();
    }
    USER_MODULE_COUNT.store(0, Ordering::Release);
    // Deque class/epoch caches point at the program's class objects; drop them
    // before the roots below disappear.
    crate::modules::collections::clear_deque_cache();
    crate::modules::io::clear_memio_cache();
    crate::modules::threading::forget_all_threads();
    // The lru_cache wrapper class cache is likewise generation-guarded; clear
    // it before the old heap disappears.
    crate::modules::functools::clear_lru_cache();
    // Only after the map is empty: no collection can find a value whose root
    // was already dropped.
    heap::clear_global_roots();
    crate::value::clear_const_cache();
    // The cached one-character strings were process-wide roots that are now
    // gone; drop the static slots so they are re-created for the next run.
    crate::value::clear_char_cache();
}

/// Names of the user modules recorded since the last [`reset`], sorted
/// lexicographically.
///
/// A module is recorded on its first binding and stays recorded when its last
/// binding is removed; only [`reset`] drops names. This is the discovery
/// source for the runtime module registry: a compiled user module has no
/// native spec, so its recorded bindings are the evidence that it was loaded.
/// The reserved registry pseudo-module is excluded.
pub(crate) fn module_names() -> Vec<String> {
    module_names_since(0)
}

/// Reads a runtime cache entry owned by [`REGISTRY_MODULE`].
pub(crate) fn registry_get(name: &str) -> Option<i64> {
    try_get(REGISTRY_MODULE, name)
}

/// Stores a runtime cache entry owned by [`REGISTRY_MODULE`].
pub(crate) fn registry_set(name: &str, value: i64) {
    set(REGISTRY_MODULE, name, value);
}

/// The raw `module.name` override stored in [`MODULE_ATTR_MODULE`], ignoring
/// any live `globals()` view.
#[inline]
fn stored_attribute_override(module: &str, name: &str) -> Option<i64> {
    let flags = HYDRO_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire);
    if flags == 0 {
        return None;
    }
    let wanted = override_flags(module);
    if flags & wanted != wanted {
        return None;
    }
    // The override's name in the reserved pseudo-module is `module\0name`;
    // build it on the stack so an override read does not allocate.
    let total = module
        .len()
        .checked_add(1)
        .and_then(|length| length.checked_add(name.len()))?;
    if total <= 256 {
        let mut buffer = MaybeUninit::<[u8; 256]>::uninit();
        // SAFETY: the writer fills exactly `total` bytes (module, NUL, name)
        // before reading that initialized prefix as UTF-8.
        unsafe {
            let dst = buffer.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(module.as_ptr(), dst, module.len());
            *dst.add(module.len()) = 0;
            std::ptr::copy_nonoverlapping(name.as_ptr(), dst.add(module.len() + 1), name.len());
            let bytes = std::slice::from_raw_parts(dst, total);
            let override_name = std::str::from_utf8_unchecked(bytes);
            try_get(MODULE_ATTR_MODULE, override_name)
        }
    } else {
        try_get(MODULE_ATTR_MODULE, &key(module, name))
    }
}

/// The stored attribute override of `module.name`, if the program assigned
/// one.
///
/// Overrides shadow the native spec default for reads, calls and constants;
/// [`attribute_overrides`] enumerates them for `vars(module)`/`dir(module)`.
/// For a compiled user module with a materialised `globals()` view, the view
/// is reconciled first so direct dict writes and deletions win over the
/// shadow override.
pub(crate) fn attribute_override(module: &str, name: &str) -> Option<i64> {
    let stored = stored_attribute_override(module, name)?;
    // For a compiled user module with a live `globals()` view, the view is the
    // module namespace: a direct `g["name"] = value` or `del g["name"]` after
    // `setattr(module, ...)` must win over the shadow override.
    if is_user_module(module)
        && hydro_ir::stdlib::module(module).is_none()
        && view_active()
        && registry_get_view(module).is_some()
    {
        let stored_global = try_get(module, name);
        let value = view_read(module, name, stored_global);
        match value {
            Some(current) => {
                if current != stored {
                    set_attribute_override(module, name, current);
                }
            }
            None => {
                let _ = remove_attribute_override(module, name);
            }
        }
        return value;
    }
    Some(stored)
}

/// `module.name = value`: records the override, keeping `value` rooted for as
/// long as the entry lives.
pub(crate) fn set_attribute_override(module: &str, name: &str, value: i64) {
    HYDRO_ATTRIBUTE_OVERRIDES.fetch_or(override_flags(module), Ordering::AcqRel);
    set(MODULE_ATTR_MODULE, &key(module, name), value);
}

/// `del module.name` for an overridden attribute: drops the override, which
/// makes the native spec default (or the absence of the name) visible again.
pub(crate) fn remove_attribute_override(module: &str, name: &str) -> bool {
    if HYDRO_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire) == 0 {
        return false;
    }
    remove(MODULE_ATTR_MODULE, &key(module, name))
}

/// Every `(name, value)` attribute override of `module`, sorted by name.
pub(crate) fn attribute_overrides(module: &str) -> Vec<(String, i64)> {
    if HYDRO_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let module_prefix = format!("{module}\0");
    let store_prefix = format!("{MODULE_ATTR_MODULE}\0");
    let globals = read_globals();
    let mut entries: Vec<(String, i64)> = globals
        .iter()
        .filter_map(|(key, value)| {
            let name = key
                .strip_prefix(store_prefix.as_str())?
                .strip_prefix(module_prefix.as_str())?;
            Some((name.to_string(), value.get()?))
        })
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

/// Removes `module.name`, reporting whether the binding existed.
///
/// The cached `globals()` view is updated too: a live view must not keep
/// reporting a name the program deleted.
pub(crate) fn remove(module: &str, name: &str) -> bool {
    let user_module = is_user_module(module);
    if user_module {
        // Serialise with view creation/reconciliation: a binding removed from
        // the store must never be resurrected from a concurrently published
        // view, and a deleted dict entry must drop its store binding.
        with_view_lock(|| remove_binding(module, name, user_module))
    } else {
        remove_binding(module, name, user_module)
    }
}

fn remove_binding(module: &str, name: &str, user_module: bool) -> bool {
    // Update a live view first: a concurrent global read then sees the
    // deletion and cannot mistake a stale store value for a live binding.
    let view_removed = if user_module {
        remove_from_view(module, name)
    } else {
        false
    };
    let store_key = key(module, name);
    let removed = {
        let globals = write_globals();
        let removed = globals
            .get(&store_key)
            .is_some_and(|slot| slot.value.swap(SLOT_MISSING, Ordering::AcqRel) != SLOT_MISSING);
        if removed {
            bump_version();
        }
        removed
    };
    if removed {
        if let Some(order) = write_order().get_mut(module) {
            order.retain(|bound| bound != name);
        }
    }
    if user_module {
        view_synced_remove(module, name);
    }
    removed || view_removed
}

/// Reads `name` from a materialised `globals()` dict without allocating.
pub(crate) fn view_entry_value(dict: i64, name: &str) -> Option<i64> {
    crate::value::dict_data(dict)?.get_str(name)
}

/// Sets one entry in a materialised `globals()` dict, skipping unchanged values.
fn write_view_entry(dict: i64, name: &str, value: i64) {
    if view_entry_value(dict, name) == Some(value) {
        return;
    }
    // Root the synthetic key before allocating: allocation may collect.
    let key = crate::value::str_alloc(name.to_string());
    let roots = heap::root_values(&[key, value]);
    crate::container::dict_set(dict, key, value);
    heap::release_roots(roots);
}

/// Drops `name` from the cached `globals()` view of `module`, if present.
fn remove_from_view(module: &str, name: &str) -> bool {
    if !view_active() || module.starts_with('\0') {
        return false;
    }
    let Some(dict) = registry_get_view(module) else {
        return false;
    };
    if view_entry_value(dict, name).is_none() {
        return false;
    }
    // Root the synthetic key before locking the dict: allocation may collect.
    let key = crate::value::str_alloc(name.to_string());
    let roots = heap::root_values(&[key]);
    if let Some(mut entries) = crate::value::dict_pairs_mut(dict) {
        let _ = entries.remove(key);
    }
    heap::release_roots(roots);
    true
}

/// `del module.name`: removes the binding and returns the ABI dummy value.
/// A missing binding raises `NameError`, like CPython's `del` of an undefined
/// module name. An attribute override stored for the same name is dropped too,
/// so module-scope `del` cannot leave a stale shadow behind.
pub(crate) fn delete_value(module: &str, name: &str) -> i64 {
    let removed = remove(module, name);
    let overridden = remove_attribute_override(module, name);
    if removed || overridden {
        NONE
    } else {
        exc::raise_with_message(NAME_ERROR, &format!("name '{name}' is not defined"))
    }
}

/// Stores `value` and returns the ABI dummy value (`None`).
///
/// A module attribute override already stored for the name is refreshed so
/// `module.name` cannot keep reporting a stale value after module-scope code
/// rebinds the same global.
pub(crate) fn set_value(module: &str, name: &str, value: i64) -> i64 {
    set(module, name, value);
    // `set` already refreshed a live view; this also covers callers that use
    // `set_value` as the single module-assignment entry point.
    set_in_view(module, name, value);
    if attribute_override(module, name).is_some() {
        set_attribute_override(module, name, value);
    }
    NONE
}

/// Every `(name, value)` binding of `module`, in module-dict insertion order.
///
/// The runtime owns no per-module dict object, so introspection
/// (`globals()`, `vars(module)`, `dir(module)`) reads this side store. Names
/// are reported in first-binding order (CPython's module `__dict__`); any name
/// the order map does not know (none today) is appended sorted. The reserved
/// registry pseudo-module is a different module name, so its cache entries
/// never appear here.
pub(crate) fn entries(module: &str) -> Vec<(String, i64)> {
    let prefix = format!("{module}\0");
    let globals = read_globals();
    let mut found: HashMap<&str, i64> = globals
        .iter()
        .filter_map(|(key, value)| {
            key.strip_prefix(prefix.as_str())
                .and_then(|name| Some((name, value.get()?)))
        })
        .collect();
    let mut entries = Vec::with_capacity(found.len());
    let order = read_order();
    if let Some(names) = order.get(module) {
        for name in names {
            if let Some(value) = found.remove(name.as_str()) {
                entries.push((name.clone(), value));
            }
        }
    }
    let mut rest: Vec<(&str, i64)> = found.into_iter().collect();
    rest.sort_by(|left, right| left.0.cmp(right.0));
    entries.extend(
        rest.into_iter()
            .map(|(name, value)| (name.to_string(), value)),
    );
    entries
}

/// Binding names of `module`, in insertion order; see [`entries`].
pub(crate) fn names(module: &str) -> Vec<String> {
    entries(module).into_iter().map(|(name, _)| name).collect()
}

/// Registry key of the live `globals()` dict cached for `module`.
fn view_key(module: &str) -> String {
    format!("globals.view:{module}")
}

/// Reads the cached `globals()` dict for `module` without allocating its
/// registry key on a miss.
fn registry_get_view(module: &str) -> Option<i64> {
    const PREFIX: &str = "globals.view:";
    let Some(total) = PREFIX.len().checked_add(module.len()) else {
        return registry_get(&view_key(module));
    };
    if total <= 256 {
        let mut buffer = MaybeUninit::<[u8; 256]>::uninit();
        // SAFETY: the writer fills exactly `total` bytes (prefix + module)
        // before reading that initialized prefix as UTF-8.
        unsafe {
            let dst = buffer.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(PREFIX.as_ptr(), dst, PREFIX.len());
            std::ptr::copy_nonoverlapping(module.as_ptr(), dst.add(PREFIX.len()), module.len());
            let bytes = std::slice::from_raw_parts(dst, total);
            let key_name = std::str::from_utf8_unchecked(bytes);
            registry_get(key_name)
        }
    } else {
        registry_get(&view_key(module))
    }
}

/// Whether the registry entry for `module`'s `globals()` view is present in
/// `globals`. Caller holds the store lock; this allocates no key on the
/// common short-module path.
fn globals_contains_view(globals: &GlobalMap, module: &str) -> bool {
    const PREFIX: &str = "globals.view:";
    let Some(total) = REGISTRY_MODULE
        .len()
        .checked_add(1)
        .and_then(|n| n.checked_add(PREFIX.len()))
        .and_then(|n| n.checked_add(module.len()))
    else {
        return globals.contains_key(&key(REGISTRY_MODULE, &view_key(module)));
    };
    if total <= 256 {
        let mut buffer = [0u8; 256];
        let mut pos = 0;
        buffer[pos..pos + REGISTRY_MODULE.len()].copy_from_slice(REGISTRY_MODULE.as_bytes());
        pos += REGISTRY_MODULE.len();
        buffer[pos] = 0;
        pos += 1;
        buffer[pos..pos + PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
        pos += PREFIX.len();
        buffer[pos..pos + module.len()].copy_from_slice(module.as_bytes());
        pos += module.len();
        // SAFETY: both parts are valid UTF-8 and the separator is NUL.
        let store_key = unsafe { std::str::from_utf8_unchecked(&buffer[..pos]) };
        return globals.contains_key(store_key);
    }
    globals.contains_key(&key(REGISTRY_MODULE, &view_key(module)))
}

/// The live `globals()` mapping of `module`, created on first use.
///
/// One `dict` is cached per module (CPython exposes a stable module
/// `__dict__`), so `globals() is globals()` and item writes through the same
/// view accumulate. Every call refreshes the cached dict from the runtime
/// global store first, then publishes keys that only exist in the view back
/// into the store: `g = globals(); g["x"] = v` is therefore visible to later
/// static reads and `getattr(module, "x")`.
pub(crate) fn view(module: &str) -> i64 {
    with_view_lock(|| view_locked(module))
}

fn view_locked(module: &str) -> i64 {
    if let Some(cached) = registry_get_view(module) {
        sync_view_locked(module, cached);
        return cached;
    }
    // Two threads may race to create the first `globals()` dict of a module.
    // Build ours outside the store lock (allocating may collect), root it, and
    // keep whichever dict won the insertion so every thread observes the same
    // module `__dict__` identity. A losing dict stays rooted conservatively,
    // like any replaced global.
    let dict = crate::value::dict_new(Vec::new());
    heap::add_global_root(dict);
    // Populate the dict and initialise its baseline from the store BEFORE
    // publishing the registry entry or active flag. A reader can then only
    // observe a complete view, and a binding added while this creation runs is
    // either included in this snapshot or arrives afterwards and updates both
    // the dict and baseline under this same lock.
    let pairs = entries(module);
    let mut base = SyncedNames::default();
    for (name, value) in pairs {
        let key = crate::value::str_alloc(name.clone());
        let roots = heap::root_values(&[key, value]);
        crate::container::dict_set(dict, key, value);
        heap::release_roots(roots);
        base.insert(name, value);
    }
    view_synced_replace(module, base);
    // Publish the active flag before the registry entry so any reader that
    // observes the view starts consulting it immediately.
    GLOBALS_VIEW_ACTIVE.store(true, Ordering::Release);
    let view_name = view_key(module);
    let store_key = key(REGISTRY_MODULE, &view_name);
    let existing = {
        let mut globals = write_globals();
        match globals.get(&store_key) {
            Some(slot) => slot.get().unwrap_or(dict),
            None => {
                globals.insert(
                    store_key,
                    GlobalSlot::new(REGISTRY_MODULE, &view_name, dict),
                );
                // Publishing the view marks every existing slot of this
                // module under the same store lock, so a slot inserted by a
                // concurrent `set` either sees the registry entry (and marks
                // itself) or is visible here to be marked.
                for slot in globals.values() {
                    if slot.is_for_module(module) {
                        slot.mark_view();
                    }
                }
                bump_version();
                dict
            }
        }
    };
    if existing != dict {
        // Defensive: a registry entry that did not come through this locked
        // path won; reconcile against it before returning its identity.
        sync_view_locked(module, existing);
    }
    existing
}

/// Refreshes `dict` from the global store, then stores view-only keys.
fn sync_view(module: &str, dict: i64) {
    with_view_lock(|| sync_view_locked(module, dict));
}

fn sync_view_locked(module: &str, dict: i64) {
    // Snapshot both sides before mutating either: `set` installs a root and
    // must not run while the dict slice is borrowed through a re-entrant path.
    let view_pairs: Vec<(String, i64)> = crate::value::as_dict(dict)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|(key, value)| {
                    crate::value::as_str(*key).map(|name| (name.to_string(), *value))
                })
                .collect()
        })
        .unwrap_or_default();
    let store_pairs = entries(module);
    let mut base = view_synced_snapshot(module);
    let store_map: HashMap<&str, i64> = store_pairs
        .iter()
        .map(|(name, value)| (name.as_str(), *value))
        .collect();
    let view_names: HashSet<&str> = view_pairs.iter().map(|(name, _)| name.as_str()).collect();
    let mut view_updates: Vec<(String, i64)> = Vec::new();
    let mut store_publishes: Vec<(String, i64)> = Vec::new();
    let mut store_removals: Vec<String> = Vec::new();
    // A dict value that differs from its store slot is a user write through
    // `globals()[...]` and wins over the stale side store entry.
    for (name, view_value) in &view_pairs {
        match store_map.get(name.as_str()) {
            Some(&store_value) if store_value == *view_value => {
                base.insert(name.clone(), *view_value);
            }
            Some(&store_value) => match base.get(name.as_str()) {
                // The view still holds the last synced value while the store
                // moved: this is a pending store update, so the store wins.
                Some(&synced) if synced == *view_value => {
                    view_updates.push((name.clone(), store_value));
                    base.insert(name.clone(), store_value);
                }
                // The store still holds the synced baseline: the dict was
                // written by the program, so the view wins.
                _ => {
                    store_publishes.push((name.clone(), *view_value));
                    base.insert(name.clone(), *view_value);
                }
            },
            None => {
                store_publishes.push((name.clone(), *view_value));
                base.insert(name.clone(), *view_value);
            }
        }
    }
    // A store binding that never reached the view is a pending store update;
    // one that was previously synced and is now missing was deleted through
    // the dict and must leave the store too.
    for (name, store_value) in &store_pairs {
        if view_names.contains(name.as_str()) {
            continue;
        }
        match base.get(name.as_str()) {
            Some(&synced) if synced == *store_value => {
                store_removals.push(name.clone());
                base.remove(name.as_str());
            }
            _ => {
                view_updates.push((name.clone(), *store_value));
                base.insert(name.clone(), *store_value);
            }
        }
    }
    base.retain(|name, _| {
        view_names.contains(name.as_str()) || store_map.contains_key(name.as_str())
    });
    for (name, value) in view_updates {
        let key = crate::value::str_alloc(name);
        let roots = heap::root_values(&[key, value]);
        crate::container::dict_set(dict, key, value);
        heap::release_roots(roots);
    }
    for (name, value) in store_publishes {
        set(module, &name, value);
    }
    for name in store_removals {
        remove(module, &name);
        // A dict deletion also drops any stale `module.name` shadow.
        let _ = remove_attribute_override(module, &name);
    }
    view_synced_replace(module, base);
    bump_version();
}

/// Reads `module.name` from the store, falling back to the cached
/// `globals()` view for names a program bound with `globals()[name] = value`.
pub(crate) fn lookup(module: &str, name: &str) -> Option<i64> {
    let stored = try_get(module, name);
    if !view_active() || !is_user_module(module) {
        return stored;
    }
    view_read(module, name, stored)
}

/// Reconciles one name with a live `globals()` view and returns the value the
/// program currently sees (or `None` when the name was deleted).
///
/// Direct dict writes publish to the store, store updates missing from the
/// view are copied into it, and a synced binding deleted from the dict is
/// removed from the store. The no-view fast path never calls this.
pub(crate) fn view_read(module: &str, name: &str, stored: Option<i64>) -> Option<i64> {
    if !view_active() || !is_user_module(module) {
        return stored;
    }
    // Fast path for modules without a view: no lock is taken.
    let Some(dict) = registry_get_view(module) else {
        return stored;
    };
    // Lock-free path when the store, view and synced baseline already agree:
    // the locked path would take the same equality branch and mutate nothing.
    if let Some(store_value) = stored {
        if view_entry_value(dict, name) == Some(store_value)
            && view_synced_get(module, name) == Some(store_value)
        {
            return stored;
        }
    }
    with_view_lock(|| view_read_locked(module, name, stored))
}

fn view_read_locked(module: &str, name: &str, stored: Option<i64>) -> Option<i64> {
    if !view_active() || !is_user_module(module) {
        return stored;
    }
    let Some(dict) = registry_get_view(module) else {
        return stored;
    };
    let view_value = view_entry_value(dict, name);
    let base = view_synced_get(module, name);
    match (view_value, stored) {
        (Some(current), Some(store_value)) => {
            if current != store_value {
                match base {
                    // The view still holds the synced baseline: the store
                    // moved independently, so publish the store into the view.
                    Some(synced) if synced == current => {
                        write_view_entry(dict, name, store_value);
                        view_synced_set(module, name, store_value);
                        return Some(store_value);
                    }
                    // The store still holds the synced baseline: the program
                    // wrote through the dict, so publish it to the store.
                    Some(synced) if synced == store_value => {
                        set(module, name, current);
                    }
                    // No usable baseline: direct dict writes win.
                    _ => set(module, name, current),
                }
            } else if base != Some(store_value) {
                view_synced_set(module, name, store_value);
            }
            Some(current)
        }
        (Some(current), None) => {
            set(module, name, current);
            Some(current)
        }
        (None, Some(store_value)) => {
            if base == Some(store_value) {
                // The binding was synced into the view and then deleted there.
                remove(module, name);
                let _ = remove_attribute_override(module, name);
                None
            } else {
                write_view_entry(dict, name, store_value);
                view_synced_set(module, name, store_value);
                Some(store_value)
            }
        }
        (None, None) => {
            if base.is_some() {
                view_synced_remove(module, name);
            }
            None
        }
    }
}

/// Names currently held by the cached `globals()` view of `module` (empty
/// when no view was materialised yet).
pub(crate) fn view_names(module: &str) -> Vec<String> {
    let Some(dict) = registry_get_view(module) else {
        return Vec::new();
    };
    with_view_lock(|| {
        let Some(entries) = crate::value::as_dict(dict) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter_map(|(key, _)| crate::value::as_str(*key).map(str::to_string))
            .collect()
    })
}

/// Publishes `name = value` into the cached `globals()` view of `module`, if a
/// view was already materialised.
///
/// `module.name = value` stores the binding in the side store first; this keeps
/// a live `globals()` mapping in step without waiting for the next call.
pub(crate) fn set_in_view(module: &str, name: &str, value: i64) {
    if !is_user_module(module) || !view_active() {
        return;
    }
    if registry_get_view(module).is_none() {
        return;
    }
    with_view_lock(|| {
        if !view_active() || !is_user_module(module) {
            return;
        }
        let Some(dict) = registry_get_view(module) else {
            return;
        };
        write_view_entry(dict, name, value);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container;
    use crate::value::{self, encode_int};
    use std::sync::{Arc, Barrier};

    fn int(n: i64) -> i64 {
        encode_int(n).expect("representable")
    }

    fn pending_message() -> String {
        value::to_string(exc::pending_value())
    }

    /// Serialises the tests in this module.
    ///
    /// The store is process-wide, so a test that resets it must not run while
    /// another test relies on its module globals. The heap-reset lock is the
    /// single lock for process-wide runtime state: it also blocks a parallel
    /// `hydro_runtime_init` (which calls [`reset`]) from clearing the store
    /// mid-test.
    fn test_guard() -> std::sync::MutexGuard<'static, ()> {
        crate::heap::heap_reset_test_guard()
    }

    /// A cached read may trust a remembered agreement only while the store,
    /// the `globals()` dict and the baseline all still hold that value.
    #[test]
    fn agreed_view_value_expires_with_every_change() {
        let _guard = test_guard();
        reset();
        exc::init();
        set("agreed_mod", "x", int(1));
        let dict = view("agreed_mod");
        let slot = slot("agreed_mod", "x").expect("bound global");
        assert!(slot.module_has_view());
        assert_eq!(get("agreed_mod", "x"), int(1));
        slot.remember_view();
        if !heap::is_shared() {
            assert_eq!(slot.agreed_view_value(), Some(int(1)));
        }

        // A write through the dictionary, then one through the store.
        container::dict_set(dict, value::str_from_bytes(b"x"), int(2));
        assert_eq!(slot.agreed_view_value(), None);
        assert_eq!(get("agreed_mod", "x"), int(2));
        slot.remember_view();
        set("agreed_mod", "x", int(3));
        assert_eq!(slot.agreed_view_value(), None);
        assert_eq!(get("agreed_mod", "x"), int(3));
        reset();
    }

    #[test]
    fn an_override_flags_only_its_own_module() {
        let _guard = test_guard();
        reset();
        exc::init();
        set_attribute_override("json", "marker", int(1));
        let flags = HYDRO_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire);
        assert_eq!(flags & (OVERRIDE_BUILTINS | OVERRIDE_MATH), 0);
        assert_eq!(attribute_override("json", "marker"), Some(int(1)));
        assert_eq!(attribute_override("builtins", "len"), None);

        set_attribute_override("builtins", "len", int(2));
        let flags = HYDRO_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire);
        assert_eq!(
            flags & (OVERRIDE_BUILTINS | OVERRIDE_MATH),
            OVERRIDE_BUILTINS
        );
        assert_eq!(attribute_override("builtins", "len"), Some(int(2)));
        reset();
    }

    #[test]
    fn set_and_get_roundtrip() {
        let _guard = test_guard();
        reset();
        exc::init();
        assert_eq!(set_value("app", "counter", int(7)), NONE);
        assert_eq!(get("app", "counter"), int(7));
        assert!(!exc::pending());

        // Replacing keeps the latest value.
        set("app", "counter", int(8));
        assert_eq!(get("app", "counter"), int(8));
    }

    #[test]
    fn missing_global_raises_name_error() {
        let _guard = test_guard();
        reset();
        exc::init();
        assert_eq!(get("app", "missing"), NONE);
        assert_eq!(exc::pending_tag(), NAME_ERROR as i64);
        assert_eq!(pending_message(), "name 'missing' is not defined");
    }

    #[test]
    fn get_falls_back_to_the_builtins_namespace() {
        let _guard = test_guard();
        reset();
        exc::init();
        // CPython's LOAD_GLOBAL continues into builtins after the module
        // namespace, so a builtin name resolves without a module binding.
        assert_ne!(get("mod", "len"), NONE);
        assert!(!exc::pending());

        // `builtins.len = value` is stored as an attribute override and must
        // win over the native function for a dynamic builtin lookup.
        set_attribute_override("builtins", "len", int(7));
        assert_eq!(get("mod", "len"), int(7));
        assert!(!exc::pending());

        // Dropping the override restores the native value.
        assert!(remove_attribute_override("builtins", "len"));
        assert_ne!(get("mod", "len"), int(7));
        assert!(!exc::pending());

        // A name the builtins module does not expose still raises NameError
        // rather than leaking the builtins lookup's AttributeError.
        assert_eq!(get("mod", "not_a_builtin"), NONE);
        assert_eq!(exc::pending_tag(), NAME_ERROR as i64);
        assert_eq!(pending_message(), "name 'not_a_builtin' is not defined");
    }

    #[test]
    fn get_falls_back_to_globals_view() {
        let _guard = test_guard();
        reset();
        exc::init();
        // `g = globals(); g["x"] = 1` writes into the cached view without a
        // further `globals()` call, so the side store has no entry yet.
        let g = view("mod");
        let key = value::str_alloc("x".to_string());
        let roots = heap::root_values(&[g, key]);
        container::dict_set(g, key, int(1));
        heap::release_roots(roots);
        assert_eq!(try_get("mod", "x"), None);
        assert_eq!(get("mod", "x"), int(1));
        assert!(!exc::pending());

        // Names absent from both the store and the view still raise.
        assert_eq!(get("mod", "absent"), NONE);
        assert_eq!(exc::pending_tag(), NAME_ERROR as i64);
        assert_eq!(pending_message(), "name 'absent' is not defined");
    }

    #[test]
    fn modules_are_separate_namespaces() {
        let _guard = test_guard();
        reset();
        exc::init();
        set("first", "value", int(1));
        set("second", "value", int(2));
        assert_eq!(get("first", "value"), int(1));
        assert_eq!(get("second", "value"), int(2));
        // A name only resolves in its own module.
        assert_eq!(get("third", "value"), NONE);
        assert_eq!(exc::pending_tag(), NAME_ERROR as i64);

        exc::init();
        reset();
        assert_eq!(get("first", "value"), NONE);
        assert_eq!(exc::pending_tag(), NAME_ERROR as i64);
    }

    #[test]
    fn module_names_are_sorted_and_exclude_registry_entries() {
        let _guard = test_guard();
        reset();
        set("zebra", "value", int(1));
        set("alpha", "value", int(2));
        set("alpha", "other", int(3));
        registry_set("sys.modules", int(4));
        // The store is process-wide, so other threads may have registered
        // modules of their own: assert the ordering and our entries instead of
        // the exact list. The reserved pseudo-modules must never surface.
        let names = module_names();
        assert!(
            names.windows(2).all(|pair| pair[0] < pair[1]),
            "module names must be sorted: {names:?}"
        );
        assert!(names.contains(&"alpha".to_string()), "{names:?}");
        assert!(names.contains(&"zebra".to_string()), "{names:?}");
        assert!(
            !names.iter().any(|name| name.starts_with('\0')),
            "registry pseudo-module leaked into {names:?}"
        );

        reset();
        assert!(!module_names().contains(&"zebra".to_string()));
        assert_eq!(registry_get("sys.modules"), None);
    }

    #[test]
    fn user_module_names_are_incremental_and_append_only() {
        let _guard = test_guard();
        reset();
        assert_eq!(user_module_count(), 0);
        assert!(module_names_since(0).is_empty());

        set("zebra", "value", int(1));
        assert_eq!(user_module_count(), 1);
        assert_eq!(module_names_since(0), vec!["zebra".to_string()]);

        set("alpha", "value", int(2));
        set("alpha", "other", int(3));
        // Rebinding an existing module does not record a new name.
        set("alpha", "value", int(4));
        assert_eq!(user_module_count(), 2);
        assert_eq!(
            module_names_since(0),
            vec!["alpha".to_string(), "zebra".to_string()]
        );
        assert_eq!(module_names_since(1), vec!["alpha".to_string()]);
        assert!(module_names_since(2).is_empty());

        // Reserved pseudo-modules are not user modules and are never recorded.
        registry_set("cached", int(5));
        assert_eq!(user_module_count(), 2);
        let names = module_names();
        assert_eq!(names, vec!["alpha".to_string(), "zebra".to_string()]);
        assert_eq!(module_names_since(0), names);

        // Names are append-only: removing a module's last binding keeps its
        // name until reset.
        assert!(remove("zebra", "value"));
        assert_eq!(try_get("zebra", "value"), None);
        assert_eq!(
            module_names(),
            vec!["alpha".to_string(), "zebra".to_string()]
        );
        assert_eq!(user_module_count(), 2);

        reset();
        assert_eq!(user_module_count(), 0);
        assert!(module_names_since(0).is_empty());
        assert!(module_names().is_empty());
    }

    #[test]
    fn reset_invalidates_registry_entries() {
        let _guard = test_guard();
        reset();
        registry_set("sys.path", int(11));
        assert_eq!(registry_get("sys.path"), Some(int(11)));
        reset();
        assert_eq!(registry_get("sys.path"), None);
    }

    #[test]
    fn globals_are_visible_across_threads() {
        let _guard = test_guard();
        reset();
        exc::init();

        // Two plain OS threads (not runtime threads) share the module store.
        // Each binds its own module, waits until both bindings exist, then
        // reads the other thread's module before exiting.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let alpha = {
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                set("cross.alpha", "value", int(11));
                barrier.wait();
                assert_eq!(get("cross.beta", "value"), int(22));
            })
        };
        let beta = {
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                set("cross.beta", "value", int(22));
                barrier.wait();
                assert_eq!(get("cross.alpha", "value"), int(11));
            })
        };
        alpha.join().expect("alpha thread");
        beta.join().expect("beta thread");

        // Both writer threads are gone; the bindings stay visible, which a
        // thread-local store could not provide.
        assert_eq!(get("cross.alpha", "value"), int(11));
        assert_eq!(get("cross.beta", "value"), int(22));
        let names = module_names();
        assert!(names.contains(&"cross.alpha".to_string()), "{names:?}");
        assert!(names.contains(&"cross.beta".to_string()), "{names:?}");
        assert_eq!(entries("cross.alpha"), vec![("value".to_string(), int(11))]);
        assert!(!exc::pending());
        reset();
    }

    #[test]
    fn reset_drops_process_wide_roots() {
        let _guard = test_guard();
        reset();
        let rooted = int(1_234_567_890_123);
        set("rooted", "value", rooted);
        // The collector must keep a global alive after the writing thread
        // exits, and only for as long as it is bound.
        assert!(heap::global_root_contains(rooted));
        assert_eq!(get("rooted", "value"), rooted);

        let replacement = int(1_234_567_890_124);
        set("rooted", "value", replacement);
        assert!(!heap::global_root_contains(rooted));
        assert!(remove("rooted", "value"));
        assert!(!heap::global_root_contains(replacement));
        assert_eq!(try_get("rooted", "value"), None);
        set("rooted", "value", rooted);
        assert_eq!(get("rooted", "value"), rooted);
        assert_eq!(entries("rooted"), vec![("value".to_string(), rooted)]);

        // A fresh program run drops the globals and the roots together.
        reset();
        assert!(!heap::global_root_contains(rooted));
        assert_eq!(try_get("rooted", "value"), None);
        assert!(!module_names().contains(&"rooted".to_string()));
    }

    #[test]
    fn concurrent_view_creation_preserves_module_globals() {
        let _guard = test_guard();
        reset();
        exc::init();

        // A large unrelated store widens the window between publishing a view
        // and reconciling it, so concurrent readers reliably land inside it.
        const NOISE: usize = 8000;
        for index in 0..NOISE {
            set("race.noise", &format!("n{index}"), int(index as i64));
        }
        const MODULES: usize = 64;
        const BINDINGS: usize = 24;
        for module in 0..MODULES {
            for binding in 0..BINDINGS {
                set(
                    &format!("race.mod{module}"),
                    &format!("g{binding}"),
                    int((module * BINDINGS + binding) as i64),
                );
            }
        }

        const READERS: usize = 4;
        let done = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(READERS + 1));
        let finish = Arc::new(Barrier::new(READERS + 1));
        std::thread::scope(|scope| {
            for reader in 0..READERS {
                let done = Arc::clone(&done);
                let start = Arc::clone(&start);
                let finish = Arc::clone(&finish);
                scope.spawn(move || {
                    for module in 0..MODULES {
                        let module = format!("race.mod{module}");
                        start.wait();
                        while !done.load(Ordering::Acquire) {
                            for binding in 0..BINDINGS {
                                let name = format!("g{}", (binding + reader) % BINDINGS);
                                let _ = lookup(&module, &name);
                            }
                        }
                        finish.wait();
                    }
                });
            }
            for module in 0..MODULES {
                let module = format!("race.mod{module}");
                done.store(false, Ordering::Release);
                start.wait();
                let _ = view(&module);
                done.store(true, Ordering::Release);
                finish.wait();
            }
        });

        for module_index in 0..MODULES {
            let module = format!("race.mod{module_index}");
            // The freshly published view must already contain every binding,
            // and no concurrent read may have deleted a live global.
            let names = view_names(&module);
            for binding in 0..BINDINGS {
                let name = format!("g{binding}");
                assert!(
                    names.contains(&name),
                    "{module} view missing {name}: {names:?}"
                );
                let expected = int((module_index * BINDINGS + binding) as i64);
                assert_eq!(try_get(&module, &name), Some(expected), "{module}.{name}");
                assert_eq!(lookup(&module, &name), Some(expected), "{module}.{name}");
            }
        }

        // A freshly created view includes all pre-existing bindings directly.
        reset();
        exc::init();
        set("fresh.view", "alpha", int(1));
        set("fresh.view", "beta", int(2));
        let _ = view("fresh.view");
        let mut fresh = view_names("fresh.view");
        fresh.sort();
        assert_eq!(fresh, vec!["alpha".to_string(), "beta".to_string()]);
        assert_eq!(lookup("fresh.view", "alpha"), Some(int(1)));
        assert_eq!(lookup("fresh.view", "beta"), Some(int(2)));
        reset();
    }
}
