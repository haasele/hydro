//! Module-level globals.
//!
//! Hydro compiles each module body straight-line and keeps no Python module
//! object for user modules, so `global`/module-scope names need a side store
//! that survives across functions. The store is process-wide and keyed by
//! `module + "\0" + name`, mirroring CPython's per-module dictionaries: when
//! one thread binds a module global, every other thread sees it, exactly as it
//! would through a shared CPython module object.
//!
//! Values are owned by Rust memory the collector cannot scan, so every stored
//! value is also installed as a process-wide root
//! ([`heap::add_global_root`]). Unlike a thread root, a global root survives
//! the exit of the thread that stored the value and is marked by a collection
//! running on any thread. Conservative retention is enough for this slice:
//! replaced values stay rooted until the runtime resets.
//!
//! Module attribute assignments (`module.name = value`) need a per-module
//! shadow of the native spec, which lives in a reserved pseudo-module of the
//! same map (see [`MODULE_ATTR_MODULE`]); [`reset`] clears it with the rest of
//! a program run.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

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

/// Version of the global store, bumped inside the write lock after every
/// mutation. The per-thread lookup cache in [`try_get`] compares against it so
/// a cached value is only reused while the store still owns that binding.
static GLOBAL_VERSION: AtomicU64 = AtomicU64::new(1);

/// Current version of the global store (also changes on [`reset`]).
pub(crate) fn version() -> u64 {
    GLOBAL_VERSION.load(Ordering::Acquire)
}

#[inline]
fn bump_version() {
    GLOBAL_VERSION.fetch_add(1, Ordering::Release);
}

/// Bounded 4-way set-associative per-thread cache of `try_get` results.
///
/// Entries carry the exact `module` and `name` bytes, the hash they were
/// indexed by, and the store version they were read at; values remain
/// owned/rooted by the global store while the version matches, so a cached
/// pointer can never outlive a reset or removal. Four ways per set and 256
/// entries overall keep distinct `(module, name)` pairs from evicting each
/// other under the constant stream of lookups in hot code.
const LOOKUP_CACHE_SETS: usize = 64;
const LOOKUP_CACHE_WAYS: usize = 4;
const LOOKUP_CACHE_KEY_MAX: usize = 96;

#[derive(Clone, Copy)]
struct LookupCacheEntry {
    version: u64,
    hash: u64,
    module_len: u16,
    total_len: u16,
    found: bool,
    value: i64,
    key: [u8; LOOKUP_CACHE_KEY_MAX],
}

const LOOKUP_CACHE_EMPTY: LookupCacheEntry = LookupCacheEntry {
    version: 0,
    hash: 0,
    module_len: 0,
    total_len: 0,
    found: false,
    value: 0,
    key: [0; LOOKUP_CACHE_KEY_MAX],
};

thread_local! {
    static LOOKUP_CACHE: RefCell<[[LookupCacheEntry; LOOKUP_CACHE_WAYS]; LOOKUP_CACHE_SETS]> =
        const { RefCell::new([[LOOKUP_CACHE_EMPTY; LOOKUP_CACHE_WAYS]; LOOKUP_CACHE_SETS]) };
}

#[inline]
fn lookup_cache_hash(module: &str, name: &str) -> u64 {
    use std::hash::Hasher as _;
    let mut hasher = crate::value::NameHasher::default();
    hasher.write(module.as_bytes());
    hasher.write(b"\0");
    hasher.write(name.as_bytes());
    hasher.finish()
}

#[inline]
fn lookup_cache_total(module: &str, name: &str) -> Option<usize> {
    let total = module.len().checked_add(1)?.checked_add(name.len())?;
    (total <= LOOKUP_CACHE_KEY_MAX).then_some(total)
}

/// Store map keyed by `module\0name`, hashed with the cheap identifier hasher
/// (every global read goes through it).
type GlobalMap = HashMap<String, i64, std::hash::BuildHasherDefault<crate::value::NameHasher>>;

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
static HAS_ATTRIBUTE_OVERRIDES: AtomicBool = AtomicBool::new(false);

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
    // Root first, publish second: a collection running on another thread must
    // never observe the map entry before the value is marked reachable.
    heap::add_global_root(value);
    let store_key = key(module, name);
    // Replacing a binding keeps its module-dict position; a first insertion
    // appends to the module's order (for user modules).
    let is_new = {
        let mut globals = write_globals();
        let is_new = !globals.contains_key(&store_key);
        globals.insert(store_key, value);
        bump_version();
        is_new
    };
    // Reserved pseudo-modules carry runtime caches, not user modules, so they
    // are neither ordered nor recorded as user modules.
    let is_user_module = !module.is_empty() && !module.starts_with('\0');
    if is_new && is_user_module {
        write_order()
            .entry(module.to_string())
            .or_default()
            .push(name.to_string());
    }
    if is_user_module {
        record_user_module(module);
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

/// Looks `module.name` up in `globals`, building the key into an
/// uninitialised stack buffer and writing only the bytes actually used.
fn lookup_in_globals(globals: &GlobalMap, module: &str, name: &str) -> Option<i64> {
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
            let store_key = std::str::from_utf8_unchecked(bytes);
            globals.get(store_key).copied()
        }
    } else {
        let store_key = key(module, name);
        globals.get(&store_key).copied()
    }
}

/// Reads `module.name` from the store only, without raising; used by runtime
/// import internals and by [`sync_view`], which must not observe view-only
/// bindings. Public reads use [`get`]/[`lookup`], which also consult the
/// cached `globals()` view.
pub(crate) fn try_get(module: &str, name: &str) -> Option<i64> {
    // Attribute overrides change module resolution semantics; bypass the
    // lookup cache while any override is installed.
    if !HAS_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire) {
        if let Some(total) = lookup_cache_total(module, name) {
            // Hash once for both the set index and the entry tag.
            let hash = lookup_cache_hash(module, name);
            let set = (hash as usize) & (LOOKUP_CACHE_SETS - 1);
            let version = GLOBAL_VERSION.load(Ordering::Acquire);
            let hit = LOOKUP_CACHE.with(|cache| {
                let cache = cache.borrow();
                for entry in &cache[set] {
                    if entry.version == version
                        && entry.hash == hash
                        && entry.module_len as usize == module.len()
                        && entry.total_len as usize == total
                        && &entry.key[..module.len()] == module.as_bytes()
                        && entry.key[module.len()] == 0
                        && &entry.key[module.len() + 1..total] == name.as_bytes()
                    {
                        return Some(if entry.found { Some(entry.value) } else { None });
                    }
                }
                None
            });
            if let Some(cached) = hit {
                return cached;
            }
            // Read the store and the version under the same read lock: writers
            // mutate and bump under the write lock, so the recorded version
            // always matches the value observed here.
            let (current, found) = {
                let globals = read_globals();
                let found = lookup_in_globals(&globals, module, name);
                (GLOBAL_VERSION.load(Ordering::Acquire), found)
            };
            LOOKUP_CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                let set_entries = &mut cache[set];
                // Prefer a slot invalidated by a store version change; only
                // when all ways are current evict the oldest insertion (ways
                // stay ordered from oldest to newest).
                let mut target = LOOKUP_CACHE_WAYS - 1;
                for (way, entry) in set_entries.iter().enumerate() {
                    if entry.version != current {
                        target = way;
                        break;
                    }
                }
                if set_entries[target].version == current {
                    for way in 0..LOOKUP_CACHE_WAYS - 1 {
                        set_entries[way] = set_entries[way + 1];
                    }
                }
                let entry = &mut set_entries[target];
                entry.version = current;
                entry.hash = hash;
                entry.module_len = module.len() as u16;
                entry.total_len = total as u16;
                entry.found = found.is_some();
                entry.value = found.unwrap_or(0);
                entry.key[..module.len()].copy_from_slice(module.as_bytes());
                entry.key[module.len()] = 0;
                entry.key[module.len() + 1..total].copy_from_slice(name.as_bytes());
            });
            return found;
        }
    }
    let globals = read_globals();
    lookup_in_globals(&globals, module, name)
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
    {
        let mut globals = write_globals();
        globals.clear();
        bump_version();
    }
    write_order().clear();
    HAS_ATTRIBUTE_OVERRIDES.store(false, Ordering::Release);
    {
        let mut user_modules = USER_MODULES
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        user_modules.names.clear();
        user_modules.seen.clear();
    }
    USER_MODULE_COUNT.store(0, Ordering::Release);
    // Function attribute dictionaries are keyed by generated wrapper; the
    // wrappers belong to the program being dropped.
    crate::value::clear_shared_function_attributes();
    // Deque class/epoch caches point at the program's class objects; drop them
    // before the roots below disappear.
    crate::modules::collections::clear_deque_cache();
    // The lru_cache wrapper class cache is likewise generation-guarded; clear
    // it before the old heap disappears.
    crate::modules::functools::clear_lru_cache();
    // Only after the map is empty: no collection can find a value whose root
    // was already dropped.
    heap::clear_global_roots();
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

/// The stored attribute override of `module.name`, if the program assigned
/// one.
///
/// Overrides shadow the native spec default for reads, calls and constants;
/// [`attribute_overrides`] enumerates them for `vars(module)`/`dir(module)`.
pub(crate) fn attribute_override(module: &str, name: &str) -> Option<i64> {
    if !HAS_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire) {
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

/// `module.name = value`: records the override, keeping `value` rooted for as
/// long as the entry lives.
pub(crate) fn set_attribute_override(module: &str, name: &str, value: i64) {
    HAS_ATTRIBUTE_OVERRIDES.store(true, Ordering::Release);
    set(MODULE_ATTR_MODULE, &key(module, name), value);
}

/// `del module.name` for an overridden attribute: drops the override, which
/// makes the native spec default (or the absence of the name) visible again.
pub(crate) fn remove_attribute_override(module: &str, name: &str) -> bool {
    if !HAS_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire) {
        return false;
    }
    remove(MODULE_ATTR_MODULE, &key(module, name))
}

/// Every `(name, value)` attribute override of `module`, sorted by name.
pub(crate) fn attribute_overrides(module: &str) -> Vec<(String, i64)> {
    if !HAS_ATTRIBUTE_OVERRIDES.load(Ordering::Acquire) {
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
            Some((name.to_string(), *value))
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
    let store_key = key(module, name);
    let removed = {
        let mut globals = write_globals();
        let removed = globals.remove(&store_key).is_some();
        bump_version();
        removed
    };
    if removed {
        if let Some(order) = write_order().get_mut(module) {
            order.retain(|bound| bound != name);
        }
        remove_from_view(module, name);
    }
    removed
}

/// Drops `name` from the cached `globals()` view of `module`, if present.
fn remove_from_view(module: &str, name: &str) {
    let Some(dict) = registry_get_view(module) else {
        return;
    };
    let present = crate::value::as_dict(dict)
        .map(|entries| {
            entries
                .iter()
                .any(|(key, _)| crate::value::as_str(*key) == Some(name))
        })
        .unwrap_or(false);
    if !present {
        return;
    }
    // Root the synthetic key before locking the dict: allocation may collect.
    let key = crate::value::str_alloc(name.to_string());
    let roots = heap::root_values(&[key]);
    if let Some(mut entries) = crate::value::dict_pairs_mut(dict) {
        let _ = entries.remove(key);
    }
    heap::release_roots(roots);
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
        .filter_map(|(key, value)| key.strip_prefix(prefix.as_str()).map(|name| (name, *value)))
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

/// The live `globals()` mapping of `module`, created on first use.
///
/// One `dict` is cached per module (CPython exposes a stable module
/// `__dict__`), so `globals() is globals()` and item writes through the same
/// view accumulate. Every call refreshes the cached dict from the runtime
/// global store first, then publishes keys that only exist in the view back
/// into the store: `g = globals(); g["x"] = v` is therefore visible to later
/// static reads and `getattr(module, "x")`.
pub(crate) fn view(module: &str) -> i64 {
    if let Some(cached) = registry_get_view(module) {
        sync_view(module, cached);
        return cached;
    }
    // Two threads may race to create the first `globals()` dict of a module.
    // Build ours outside the store lock (allocating may collect), root it, and
    // keep whichever dict won the insertion so every thread observes the same
    // module `__dict__` identity. A losing dict stays rooted conservatively,
    // like any replaced global.
    let dict = crate::value::dict_new(Vec::new());
    heap::add_global_root(dict);
    let store_key = key(REGISTRY_MODULE, &view_key(module));
    let existing = {
        let mut globals = write_globals();
        match globals.entry(store_key) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(dict);
                bump_version();
                dict
            }
        }
    };
    sync_view(module, existing);
    existing
}

/// Refreshes `dict` from the global store, then stores view-only keys.
fn sync_view(module: &str, dict: i64) {
    for (name, value) in entries(module) {
        let key = crate::value::str_alloc(name);
        let roots = heap::root_values(&[key, value]);
        crate::container::dict_set(dict, key, value);
        heap::release_roots(roots);
    }
    let Some(entries) = crate::value::as_dict(dict) else {
        return;
    };
    // Snapshot before mutating the side store: `set` installs a root and must
    // not run while the dict slice is borrowed through a re-entrant path.
    let pending: Vec<(String, i64)> = entries
        .iter()
        .filter_map(|(key, value)| {
            let name = crate::value::as_str(*key)?;
            try_get(module, name)
                .is_none()
                .then(|| (name.to_string(), *value))
        })
        .collect();
    for (name, value) in pending {
        set(module, &name, value);
    }
    bump_version();
}

/// Reads `module.name` from the store, falling back to the cached
/// `globals()` view for names a program bound with `globals()[name] = value`.
pub(crate) fn lookup(module: &str, name: &str) -> Option<i64> {
    if let Some(value) = try_get(module, name) {
        return Some(value);
    }
    let cached = registry_get_view(module)?;
    crate::value::as_dict(cached)?
        .iter()
        .find_map(|(key, value)| (crate::value::as_str(*key) == Some(name)).then_some(*value))
}

/// Names currently held by the cached `globals()` view of `module` (empty
/// when no view was materialised yet).
pub(crate) fn view_names(module: &str) -> Vec<String> {
    let Some(dict) = registry_get_view(module) else {
        return Vec::new();
    };
    let Some(entries) = crate::value::as_dict(dict) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(key, _)| crate::value::as_str(*key).map(str::to_string))
        .collect()
}

/// Publishes `name = value` into the cached `globals()` view of `module`, if a
/// view was already materialised.
///
/// `module.name = value` stores the binding in the side store first; this keeps
/// a live `globals()` mapping in step without waiting for the next call.
pub(crate) fn set_in_view(module: &str, name: &str, value: i64) {
    let Some(dict) = registry_get_view(module) else {
        return;
    };
    let key = crate::value::str_alloc(name.to_string());
    let roots = heap::root_values(&[key, value]);
    crate::container::dict_set(dict, key, value);
    heap::release_roots(roots);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container;
    use crate::value::{self, encode_int};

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
        // Storing a global installs the value as a process-wide root: the
        // collector must keep it alive after the writing thread exits.
        assert!(heap::global_root_contains(rooted));
        assert_eq!(get("rooted", "value"), rooted);

        // A fresh program run drops the globals and the roots together.
        reset();
        assert!(!heap::global_root_contains(rooted));
        assert_eq!(try_get("rooted", "value"), None);
        assert!(!module_names().contains(&"rooted".to_string()));
    }
}
