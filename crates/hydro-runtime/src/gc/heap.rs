//! Conservative mark-&-sweep collector; the algorithm is specified in
//! ARCHITECTURE §7. Contract summary:
//!
//! * Every heap object is registered here. A word is treated as a tagged heap
//!   pointer only when its low three bits are `010` *and* the decoded address
//!   is in the registry, so a stale word can keep an object alive but never
//!   dereference an unknown address.
//! * Threads start with a thread-local registry; after
//!   `_thread.start_new_thread` the heap is process-wide ([`enable_shared`])
//!   and mutex-protected. Collections are incremental: a root snapshot and a
//!   final rescan stop the world, marking and sweeping run concurrently with
//!   mutators. Insertion barriers ([`write_barrier_edge`]) publish every new
//!   edge; objects allocated while marking are born grey.
//! * [`safepoint`] runs at function entry, loop backedges and before every
//!   allocation; blocking operations park via [`blocking_enter`]/
//!   [`blocking_leave`]. There is no GIL: shared containers still need user
//!   locks.
//! * Lock order: `GLOBAL` (registry) before the heap mutex, never after.
//!   `GLOBAL` is only held after all threads are parked or briefly during the
//!   sweep partition, never across a payload drop. `GRAPH_LOCK` serialises
//!   container mutation against marking and is reentrant on one thread (user
//!   code running under a container guard may read a cell); `WORKLIST` is
//!   never held while acquiring `GRAPH_LOCK`, a queue mutex or `GLOBAL`.
//!   `GC_LOCK` is only taken with `try_lock`, so a second collector skips.
//!   `GLOBAL_ROOTS` (the process-wide root list) is taken by the mutator for
//!   an append and by the marker for its walk; the walk may take `WORKLIST`,
//!   never the reverse.
//!   `FINALIZERS` is a leaf: it may be taken under `GLOBAL` or the local heap
//!   and it may push to `WORKLIST` while holding it, but it is never held
//!   across user code, a payload drop or another GC lock. No guard is held
//!   across a safepoint or an allocation.
//!
//! Documented limits:
//!
//! * Container mutation is serialised against the marker by `GRAPH_LOCK`; a
//!   long mutation delays marking but cannot block the collector forever.
//! * An iterator's `index` is not traced, only its immutable `target`, so a
//!   partially consumed iterator keeps its whole target alive.
//! * A registered thread whose saved context cannot be bounded abandons the
//!   collection (objects are leaked) rather than scanning unsafely.
//!
//! `HydroObj` is a fixed 16-byte header and every object owns a separately
//! allocated payload, so storage is the size-class slab pool in [`alloc`]:
//! payloads are rounded to a class (8..4096 bytes, or an exact large
//! allocation), headers use their own slab class, and released cells return
//! to per-class free lists instead of the system allocator.
//!
//! # Weak references
//!
//! A weak reference (`_weakref.ReferenceType`) is an ordinary class instance
//! whose target lives in the process-wide `WeakState` side table, keyed by the
//! reference's cell address. The table stores no tagged strong edge, so
//! tracing a reference never reaches its target: a reference that is itself
//! reachable cannot keep its target alive. At the end of marking (with the
//! world stopped in shared mode, before the sweep in local mode) entries whose
//! reference object did not survive are dropped and entries whose target did
//! not survive are cleared. A resolving call during marking marks its target
//! grey, because the caller then holds a strong reference. The weak lock is
//! ordered before the `GLOBAL` heap mutex and never held across user code or a
//! payload drop.
//!
//! Armed callbacks are strong edges of the reference object (traced by the
//! instance trace and mirrored in `__callback__`). When a target is cleared,
//! the callback is taken out of the entry exactly once, its reference is
//! pinned and, if the reference would otherwise die, marked grey, and the pair
//! is queued. [`run_pending_weakref_callbacks`] invokes queued callbacks with
//! no lock held, from a generated-code safepoint, `gc.collect()`, or thread
//! exit; a raising callback is reported to stderr and its pending exception is
//! cleared. References stay pinned until their callback has run.
//!
//! `getweakrefs` pins the references it materialises into a list: the Rust
//! vector holding them is invisible to the conservative stack scan, so every
//! collection also marks the pinned references until the module releases the
//! pins (`weakrefs_unpin`).
//!
//! # Finalizers
//!
//! A class instance whose class defines `__del__` is finalized exactly once.
//! An unreachable generator whose body started and has not finished is closed
//! the same way (CPython's `_PyGen_Finalize`), so its `finally` blocks run.
//! The sweep's liveness decision is the trigger: after the final worklist
//! drain, an unreachable (white) instance is resurrected (marked grey),
//! recorded in the process-wide [`FinalizerState`] and queued; the sweep then
//! keeps it, so the method later runs on an intact object. Queued and
//! in-flight instances are marked as roots by every collection until their
//! method has run, so a collection or allocation inside `__del__` cannot free
//! the receiver. The method is invoked through the ordinary attribute
//! protocol (`C.__del__(self)`) with no lock held, from `gc.collect()`, a
//! generated-code safepoint or thread exit; a raising finalizer is reported
//! to stderr and its pending exception cleared.
//!
//! A receiver is classified against the white subgraph before it is queued:
//!
//! * **cyclic** garbage (the receiver is reachable from itself through white
//!   objects) is handled like CPython's collector: weak references to it are
//!   cleared in this cycle, *before* `__del__` runs, so a resurrecting
//!   finalizer cannot make such a reference resolve again;
//! * an **acyclic** receiver is handled like a reference-counted deallocation
//!   in CPython: its weak references stay armed while `__del__` runs and
//!   survive a resurrection.
//!
//! `gc.collect()` runs one settling collection after a drain that finalized
//! anything: an acyclic receiver that was not resurrected is still
//! unreachable then, so its weak references are cleared and the object is
//! reclaimed inside the same `gc.collect()` call. A receiver that stored
//! `self` somewhere is reachable and stays alive. The cell's record is
//! dropped when the pool reclaims it, so a reused address can be finalized
//! again.
//!
//! # Precise shadow-stack roots
//!
//! Generated code registers its live locals with [`crate::gc::roots`]. At
//! every safepoint slow path and every [`blocking_enter`] the mutator
//! publishes its active frames/ranges, so the collector marks exactly those
//! slots (validated through the address index) instead of guessing. Two modes
//! are supported, selected by `HYDRO_GC_PRECISE`:
//!
//! * **mixed** (default): precise frames/ranges are marked exactly *and*
//!   their slot extents are excluded from the conservative stack/register
//!   scan, so a stale precise slot cannot retain garbage. Rust-side frames
//!   (runtime helpers, tests) are still scanned conservatively.
//! * **strict** (`HYDRO_GC_PRECISE=1`): every conservative stack and register
//!   scan is disabled. Only precise frames/ranges, the precise roots of the
//!   running fiber chain (its resumer sets and tagged handles), pending/
//!   handled/thread roots, suspended fiber `SavedRoots`, C-API shim roots,
//!   persistent roots and process-wide global roots keep objects alive.
//!   Unregistered native stacks must root their tagged locals explicitly with
//!   [`crate::gc::roots::frame_push`] or a scope range.
//!
//! Persistent roots (`add_persistent_root`) belong to a thread registration
//! and survive ordinary collections until removed or cleared by [`reset`].
//! Out-of-stack roots come in two flavours: scoped roots (`root_values`,
//! `push_scoped_root`) live in a LIFO vector and are dropped by a
//! [`release_roots`] marker, while
//! permanent roots (`add_thread_root`) live in a separate de-duplicated vector
//! that no marker can truncate. Scoped entries are dropped by their marker;
//! both vectors are cleared by thread exit or [`reset`]. Keeping the two
//! apart is a soundness requirement: a cache such as `type()`'s native-class
//! table roots a class for the rest of the thread's life, so an unrelated
//! marker created earlier in the call stack must never be able to release it.
//! Process-wide roots (`add_global_root`) belong to no thread: they keep the
//! values of thread-independent runtime state (module globals, attribute
//! overrides, cached module views) alive after the writing thread exits, and
//! are marked by every collection on every thread. Only the program-start
//! reset drops them.
//! Stack words are read with inline assembly because they may be
//! uninitialized; those invariants are documented where they occur.

use crate::core::wait_signal::WaitSignal;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::exc;
use crate::gc::roots::{self, PublishedRoots};
use crate::value::{FunctionBody, HydroObj, ObjData, ObjDataRef, TAG_HEAP, TAG_MASK};

// The slab allocator is a private implementation detail of this collector. It
// lives in `gc/alloc.rs`; the explicit path keeps the module declaration here
// so `gc` stays a single-module subtree.
#[path = "alloc.rs"]
mod alloc;

use self::alloc::ObjectPool;

/// Default (and minimum) collection threshold (ARCHITECTURE §7).
///
/// Deliberately conservative: every collection pays a fixed cost (two
/// stop-the-world root snapshots plus the registry walk), which dominates
/// for mostly small heaps. `HYDRO_GC_THRESHOLD` overrides it; high-allocation
/// deployments may raise it to amortize that overhead. This value also seeds
/// the adaptive controller: it is the floor and the starting point.
/// `HYDRO_GC_THRESHOLD` pins the threshold exactly and disables adaptation.
const DEFAULT_THRESHOLD: usize = 10_000;

/// Upper bound of the adaptive threshold (`HYDRO_GC_MAX_THRESHOLD`).
///
/// Bounds the heap growth the controller may trade for a lower collection
/// rate, so a long pause between collections cannot grow without limit.
const DEFAULT_MAX_THRESHOLD: usize = 131_072;

/// Target share of wall time spent in completed collections, percent
/// (`HYDRO_GC_OVERHEAD_PERCENT`, accepted range 1..=50).
const DEFAULT_TARGET_OVERHEAD_PERCENT: u32 = 5;

/// Samples shorter than this are ignored: startup and tight allocation
/// bursts would otherwise swing the threshold on noise.
const MIN_ADAPTIVE_INTERVAL_US: u64 = 1_000;

/// Minimum growth of [`super::external::bytes`] since the last collection that
/// makes the next allocation collect.
///
/// Large buffers and the 1 MiB stacks of fibers are not heap objects; without
/// this trigger the object count alone would let garbage pin gigabytes before
/// the collector ever runs. The step grows with the live amount, so a large
/// live set is not rescanned after every small addition.
const EXTERNAL_TRIGGER_BYTES: u64 = 64 * 1024 * 1024;

/// Fixed-point scale of the adaptive adjustment factor.
const FACTOR_SCALE: u128 = 1_000;
/// Lower clamp of the adjustment factor (0.75×).
const MIN_FACTOR: u128 = 750;
/// Upper clamp of the adjustment factor (1.5×).
const MAX_FACTOR: u128 = 1_500;
/// Dead zone: factors within 10% of 1 leave the threshold untouched.
const FACTOR_DEAD_ZONE: u128 = 100;

/// Point-in-time snapshot of the collector's cumulative statistics.
///
/// Counters are process-wide and cover both the local (single-threaded) and
/// the shared collection path. Durations are microseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct GcStats {
    /// Completed collections since the last [`reset_gc_stats`].
    pub collections: u64,
    /// Sum of the stop-the-world pauses of those collections.
    pub pause_total_us: u64,
    /// Longest single stop-the-world pause.
    pub pause_max_us: u64,
    /// Sum of the marking phases.
    pub mark_total_us: u64,
    /// Sum of the sweeping phases.
    pub sweep_total_us: u64,
    /// Objects freed by those collections.
    pub freed_total: u64,
    /// Objects registered at snapshot time.
    pub live_objects: u64,
    /// Current effective collection threshold.
    ///
    /// In adaptive mode this is the controller's current value, not the
    /// configured default; it changes between collections.
    pub threshold: u64,
    /// Whether the adaptive threshold controller is active.
    ///
    /// False when `HYDRO_GC_THRESHOLD` pins the threshold or
    /// `HYDRO_GC_ADAPTIVE=0` disables tuning.
    pub adaptive: bool,
    /// Whether `HYDRO_GC_STRESS=1` is active.
    pub stress: bool,
    /// Whether `HYDRO_GC_PRECISE=1` (strict precise-root mode) is active.
    ///
    /// Mixed mode (the default) also marks precise frames exactly, but keeps
    /// the conservative stack/register fallback for runtime and test frames.
    pub precise: bool,
    /// Precise frames marked by the most recent collection.
    pub precise_frames: u64,
}

// Relaxed counters: they only feed a diagnostic snapshot and never
// synchronise heap state, so a torn cross-thread view is acceptable and
// cheap. Increments happen exactly once per completed collection.
static STAT_COLLECTIONS: AtomicU64 = AtomicU64::new(0);
static STAT_PAUSE_TOTAL_US: AtomicU64 = AtomicU64::new(0);
static STAT_PAUSE_MAX_US: AtomicU64 = AtomicU64::new(0);
static STAT_MARK_TOTAL_US: AtomicU64 = AtomicU64::new(0);
static STAT_SWEEP_TOTAL_US: AtomicU64 = AtomicU64::new(0);
static STAT_FREED_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Allocation calls through [`allocate`]/[`allocate_typed`] since reset.
static STAT_ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
/// Precise frames marked by the most recent collection (diagnostic only).
static STAT_PRECISE_FRAMES: AtomicU64 = AtomicU64::new(0);

/// Heap generation, bumped by every [`reset`].
///
/// Native modules cache class values (and other heap objects) per thread.
/// After a reset the old heap is gone, so a cache entry from a previous
/// generation must never be reused. The counter is the cheap invalidation
/// token those caches compare against.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Returns the current heap generation. See [`GENERATION`].
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Saturating conversion of a measured phase into whole microseconds.
fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// Records one completed collection. `pause` is the stop-the-world time
/// (local mode: the whole collection), `mark`/`sweep` are the phase times.
fn record_collection(pause: Duration, mark: Duration, sweep: Duration, freed: usize) {
    // A freed class may be reallocated at the same address: drop every cached
    // class-attribute lookup (see `value::class_lookup`).
    crate::value::bump_class_epoch();
    let pause_us = micros(pause);
    STAT_COLLECTIONS.fetch_add(1, Ordering::Relaxed);
    STAT_PAUSE_TOTAL_US.fetch_add(pause_us, Ordering::Relaxed);
    STAT_PAUSE_MAX_US.fetch_max(pause_us, Ordering::Relaxed);
    STAT_MARK_TOTAL_US.fetch_add(micros(mark), Ordering::Relaxed);
    STAT_SWEEP_TOTAL_US.fetch_add(micros(sweep), Ordering::Relaxed);
    STAT_FREED_TOTAL.fetch_add(u64::try_from(freed).unwrap_or(u64::MAX), Ordering::Relaxed);
}

/// Returns a snapshot of the collector statistics.
///
/// `live_objects` is read under the heap lock (shared mode) or from the
/// thread-local registry, exactly like `objects()`. `threshold` and
/// `adaptive` report the current heap's effective configuration (in adaptive
/// mode the value adapted so far); `stress` reflects the environment
/// configuration in effect at snapshot time.
pub fn gc_stats() -> GcStats {
    let (threshold, adaptive) = current_threshold();
    let stress = read_config().stress;
    GcStats {
        collections: STAT_COLLECTIONS.load(Ordering::Relaxed),
        pause_total_us: STAT_PAUSE_TOTAL_US.load(Ordering::Relaxed),
        pause_max_us: STAT_PAUSE_MAX_US.load(Ordering::Relaxed),
        mark_total_us: STAT_MARK_TOTAL_US.load(Ordering::Relaxed),
        sweep_total_us: STAT_SWEEP_TOTAL_US.load(Ordering::Relaxed),
        freed_total: STAT_FREED_TOTAL.load(Ordering::Relaxed),
        live_objects: objects() as u64,
        threshold: threshold as u64,
        adaptive,
        stress,
        precise: precise_mode(),
        precise_frames: STAT_PRECISE_FRAMES.load(Ordering::Relaxed),
    }
}

/// Clears the cumulative counters without touching the heap itself.
pub fn reset_gc_stats() {
    STAT_COLLECTIONS.store(0, Ordering::Relaxed);
    STAT_PAUSE_TOTAL_US.store(0, Ordering::Relaxed);
    STAT_PAUSE_MAX_US.store(0, Ordering::Relaxed);
    STAT_MARK_TOTAL_US.store(0, Ordering::Relaxed);
    STAT_SWEEP_TOTAL_US.store(0, Ordering::Relaxed);
    STAT_FREED_TOTAL.store(0, Ordering::Relaxed);
    STAT_ALLOCATIONS.store(0, Ordering::Relaxed);
    LOCAL_ALLOCATIONS.with(|count| count.set(0));
}

thread_local! {
    /// Heap-object allocations on this thread's private (pre-shared) heap.
    /// They are folded into the process-wide [`STAT_ALLOCATIONS`] counter when
    /// the heap switches to shared mode, so local hot paths avoid a locked
    /// read-modify-write while the diagnostic total stays exact.
    static LOCAL_ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

/// Counts one allocation in the current thread's private heap.
#[inline(always)]
fn count_local_allocation() {
    LOCAL_ALLOCATIONS.with(|count| count.set(count.get().wrapping_add(1)));
}

/// Counts one allocation in the shared heap.
#[inline(always)]
fn count_shared_allocation() {
    STAT_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
}

/// Total heap-object allocations through the collector since reset.
///
/// Diagnostic counter used to measure per-task allocation counts; exposed
/// through the private `gc._hydro_allocation_count` attribute.
pub(crate) fn allocation_count() -> u64 {
    STAT_ALLOCATIONS
        .load(Ordering::Relaxed)
        .saturating_add(LOCAL_ALLOCATIONS.with(Cell::get))
}

/// Finalises a 64-bit value with the SplitMix64 mixers: two xor-shift
/// multiplies followed by a xor-shift, so every input bit affects every
/// output bit.
#[inline]
fn mix64(value: u64) -> u64 {
    let value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// Fast non-cryptographic hasher for the GC's internal address index.
///
/// The index is keyed only by aligned heap addresses that the runtime handed
/// out itself (never by user-controlled bytes), so hash flooding and
/// collision attacks are not part of the threat model: a seeded SipHash buys
/// nothing here. Allocation-time `insert` and conservative stack-scan
/// `contains` are hot, so the index uses this Fx-style accumulator plus a
/// SplitMix64 finaliser instead of `RandomState`. This changes only the hash
/// function; every lookup still compares whole `usize` keys, so membership is
/// identical to a std `HashSet<usize>`.
#[derive(Default)]
pub(crate) struct AddressHasher(u64);

/// Map keyed by object or code addresses.
pub(crate) type AddressMap<V> = HashMap<usize, V, BuildHasherDefault<AddressHasher>>;

/// Set of tagged values or addresses.
type AddressKeys<K = usize> = HashSet<K, BuildHasherDefault<AddressHasher>>;

impl AddressHasher {
    #[inline]
    fn mix(&mut self, value: u64) {
        self.0 = mix64(self.0 ^ value);
    }
}

impl Hasher for AddressHasher {
    #[inline]
    fn finish(&self) -> u64 {
        mix64(self.0)
    }

    /// Byte-oriented fallback for types this index never stores. Each chunk
    /// is folded into the same accumulator, so equal byte strings still hash
    /// equally.
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.mix(u64::from_ne_bytes(word));
        }
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.mix(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64);
    }
}

/// Number of 8-byte granules covered by one [`AddressPage`].
const ADDRESS_PAGE_BITS: usize = 4096;
type AddressPage = [u64; ADDRESS_PAGE_BITS / 64];

/// Address index of the registered heap objects: a paged bitmap with one bit
/// per 8-byte granule.
///
/// Objects are allocated from slabs, so their addresses cluster. A hash set
/// paid a hash, a probe and (at every collection) a full rebuild per object;
/// here an allocation sets one bit, a sweep clears the bits of the freed
/// objects only, and consecutive objects hit the same page, which `insert`
/// remembers. Membership is exact, like the `HashSet<usize>` it replaces:
/// only addresses that were inserted answer `contains`.
struct AddressSet {
    pages: HashMap<usize, Box<AddressPage>, BuildHasherDefault<AddressHasher>>,
    len: usize,
    /// Page most recently written by `insert`/`remove` (key, location).
    /// The pointer targets the heap allocation of a `Box` owned by `pages`,
    /// which stays put while the map rehashes; it is only touched through
    /// `&mut self` and reset whenever pages are dropped or cloned.
    last: (usize, *mut AddressPage),
}

// SAFETY: `last` is a cache of a pointer into a `Box` owned by `pages` and is
// only dereferenced through `&mut self`, so the set behaves like the plain
// collection it wraps for `Send` and `Sync`.
unsafe impl Send for AddressSet {}
unsafe impl Sync for AddressSet {}

impl Default for AddressSet {
    fn default() -> Self {
        AddressSet {
            pages: HashMap::default(),
            len: 0,
            last: (usize::MAX, std::ptr::null_mut()),
        }
    }
}

impl Clone for AddressSet {
    fn clone(&self) -> Self {
        AddressSet {
            pages: self.pages.clone(),
            len: self.len,
            last: (usize::MAX, std::ptr::null_mut()),
        }
    }
}

impl std::fmt::Debug for AddressSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AddressSet({} addresses)", self.len)
    }
}

impl PartialEq for AddressSet {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len
            && self.pages.iter().all(|(key, page)| {
                other
                    .pages
                    .get(key)
                    .map_or(page.iter().all(|&word| word == 0), |theirs| {
                        **theirs == **page
                    })
            })
    }
}

impl FromIterator<usize> for AddressSet {
    fn from_iter<I: IntoIterator<Item = usize>>(iter: I) -> Self {
        let mut set = AddressSet::default();
        set.extend(iter);
        set
    }
}

impl AddressSet {
    #[inline(always)]
    fn split(addr: usize) -> (usize, usize, u64) {
        let granule = addr >> 3;
        (
            granule / ADDRESS_PAGE_BITS,
            (granule % ADDRESS_PAGE_BITS) / 64,
            1u64 << (granule % 64),
        )
    }

    #[inline(always)]
    fn page_mut(&mut self, key: usize) -> &mut AddressPage {
        if self.last.0 == key {
            // SAFETY: `last` points into a `Box` owned by `pages` (set by an
            // earlier call); pages are only dropped by methods that reset
            // `last`.
            unsafe { &mut *self.last.1 }
        } else {
            self.page_mut_slow(key)
        }
    }

    #[cold]
    #[inline(never)]
    fn page_mut_slow(&mut self, key: usize) -> &mut AddressPage {
        let page: &mut AddressPage = self
            .pages
            .entry(key)
            .or_insert_with(|| Box::new([0; ADDRESS_PAGE_BITS / 64]));
        self.last = (key, page as *mut AddressPage);
        // SAFETY: `last` was just set to a pointer into a `Box` owned by
        // `pages`; pages are only dropped by methods that reset `last`.
        unsafe { &mut *self.last.1 }
    }

    #[inline]
    fn insert(&mut self, addr: usize) -> bool {
        let (key, word, bit) = Self::split(addr);
        let page = self.page_mut(key);
        let fresh = page[word] & bit == 0;
        page[word] |= bit;
        self.len += fresh as usize;
        fresh
    }
    /// Inserts into the page cached in `last` without probing `pages`.
    ///
    /// # Safety
    ///
    /// The caller guarantees that `addr`'s page key equals `self.last.0` and
    /// that `self.last.1` points at that page's live `AddressPage`.
    #[inline(always)]
    unsafe fn insert_cached(&mut self, addr: usize) -> bool {
        let (key, word, bit) = Self::split(addr);
        debug_assert_eq!(self.last.0, key, "cached address page key mismatch");
        debug_assert!(
            !self.last.1.is_null(),
            "cached address page pointer is null"
        );
        debug_assert!(
            word < ADDRESS_PAGE_BITS / 64,
            "address page word index out of range"
        );
        // SAFETY: the caller guarantees `last.1` points at the live page for
        // `addr`'s key, and `split` keeps `word` in the page's word range.
        let page: &mut AddressPage = unsafe { &mut *self.last.1 };
        let slot = page.as_mut_ptr().add(word);
        // SAFETY: `slot` points into the cached page for this key.
        let old = unsafe { *slot };
        let fresh = old & bit == 0;
        // SAFETY: `slot` is valid and writable through the `&mut self` borrow.
        unsafe { *slot = old | bit };
        self.len += fresh as usize;
        fresh
    }

    #[inline]
    fn remove(&mut self, addr: &usize) -> bool {
        let (key, word, bit) = Self::split(*addr);
        let page: &mut AddressPage = if self.last.0 == key {
            // SAFETY: `last` points into a `Box` owned by `pages` (set by an
            // earlier call); pages are only dropped by methods that reset
            // `last`.
            unsafe { &mut *self.last.1 }
        } else {
            let Some(page) = self.pages.get_mut(&key) else {
                return false;
            };
            self.last = (key, &mut **page as *mut AddressPage);
            // SAFETY: `last` was just set to a pointer into a `Box` owned by
            // `pages`; pages are only dropped by methods that reset `last`.
            unsafe { &mut *self.last.1 }
        };
        let present = page[word] & bit != 0;
        page[word] &= !bit;
        self.len -= present as usize;
        present
    }

    #[inline]
    fn contains(&self, addr: &usize) -> bool {
        let (key, word, bit) = Self::split(*addr);
        self.pages
            .get(&key)
            .is_some_and(|page| page[word] & bit != 0)
    }

    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Pages currently allocated, as a stand-in for the capacity of the set.
    fn capacity(&self) -> usize {
        self.pages.capacity()
    }

    fn clear(&mut self) {
        self.pages.clear();
        self.len = 0;
        self.last = (usize::MAX, std::ptr::null_mut());
    }

    /// Drops the pages that no longer hold any address.
    fn shrink_to_fit(&mut self) {
        self.last = (usize::MAX, std::ptr::null_mut());
        self.pages
            .retain(|_, page| page.iter().any(|&word| word != 0));
        self.pages.shrink_to_fit();
    }

    /// Adds every address of `other` and empties it.
    fn absorb(&mut self, other: &mut AddressSet) {
        let mut added = 0usize;
        for (key, theirs) in other.pages.drain() {
            let page = self.page_mut(key);
            for (word, &incoming) in page.iter_mut().zip(theirs.iter()) {
                added += (incoming & !*word).count_ones() as usize;
                *word |= incoming;
            }
        }
        self.len += added;
        other.len = 0;
        other.last = (usize::MAX, std::ptr::null_mut());
    }
}

impl Extend<usize> for AddressSet {
    fn extend<I: IntoIterator<Item = usize>>(&mut self, iter: I) {
        for addr in iter {
            self.insert(addr);
        }
    }
}

struct HeapState {
    /// Every live heap object, in allocation order.
    objects: Vec<*mut HydroObj>,
    /// Addresses of the objects in `objects`, for O(1) conservative lookups.
    addresses: AddressSet,
    /// Backing storage for `objects`. Every registered pointer was handed out
    /// by this pool and must be released through it exactly once.
    pool: ObjectPool,
    /// Collect when the registry has grown by more than `threshold` objects
    /// since the last collection. Using growth instead of an absolute size is
    /// essential for a large live set: otherwise every allocation after a
    /// collection would trigger another full mark of the same live graph.
    ///
    /// In adaptive mode this is the controller's *current* value; it changes
    /// between collections (see [`HeapState::record_collection_timing`]).
    threshold: usize,
    /// Lower bound of an adaptive adjustment ([`DEFAULT_THRESHOLD`]).
    min_threshold: usize,
    /// Upper bound of an adaptive adjustment.
    max_threshold: usize,
    /// Target collection overhead, percent.
    target_overhead_percent: u32,
    /// Whether the adaptive controller may change `threshold`.
    adaptive: bool,
    /// Collections fed to the controller (diagnostic).
    adaptive_samples: u64,
    /// Completion time of the previous collection; the next sample measures
    /// its interval from here. `None` until the first collection.
    last_collection_at: Option<Instant>,
    /// Number of live objects observed at the end of the last collection.
    last_collection_objects: usize,
    /// Fiber-stack bytes that were still live at the end of the last
    /// collection (hysteresis base for the stack-pressure trigger).
    last_collection_external_bytes: u64,
    /// Cached object-count limit for [`HeapState::collection_due_after_one`]:
    /// `last_collection_objects.saturating_add(threshold)`.
    object_limit: usize,
    /// Cached stack-pressure limit for [`HeapState::collection_due_after_one`]:
    /// `last_collection_external_bytes` plus the growth allowance below.
    external_limit: u64,
    /// Collect before every allocation (`HYDRO_GC_STRESS=1`).
    stress: bool,
}

impl HeapState {
    #[inline]
    fn refresh_object_limit(&mut self) {
        self.object_limit = self.last_collection_objects.saturating_add(self.threshold);
    }

    #[inline]
    fn external_growth(base: u64) -> u64 {
        // At least the 64 MiB floor, and at most a 25% step above a large
        // live baseline: geometric without letting a retained baseline double
        // enough to overshoot a bounded collection ceiling.
        (base / 4).max(EXTERNAL_TRIGGER_BYTES)
    }

    #[inline]
    fn refresh_external_limit(&mut self) {
        let base = self.last_collection_external_bytes;
        self.external_limit = base.saturating_add(Self::external_growth(base));
        EXTERNAL_PRESSURE.store(false, Ordering::Relaxed);
    }

    fn new() -> HeapState {
        let config = read_config();
        HeapState {
            objects: Vec::new(),
            addresses: AddressSet::default(),
            pool: ObjectPool::new(),
            threshold: config.threshold,
            min_threshold: config.min_threshold,
            max_threshold: config.max_threshold,
            target_overhead_percent: config.target_overhead_percent,
            adaptive: config.adaptive,
            adaptive_samples: 0,
            last_collection_at: None,
            last_collection_objects: 0,
            last_collection_external_bytes: 0,
            object_limit: config.threshold,
            external_limit: EXTERNAL_TRIGGER_BYTES,
            stress: config.stress,
        }
    }

    /// Re-applies the environment configuration after a reset.
    ///
    /// A reset starts a new program run, so the adaptive controller restarts
    /// from the configured (initial) threshold as well.
    fn refresh_config(&mut self) {
        let config = read_config();
        self.threshold = config.threshold;
        self.min_threshold = config.min_threshold;
        self.max_threshold = config.max_threshold;
        self.target_overhead_percent = config.target_overhead_percent;
        self.adaptive = config.adaptive;
        self.adaptive_samples = 0;
        self.last_collection_at = None;
        self.stress = config.stress;
        self.refresh_object_limit();
    }

    /// Feeds one completed collection to the adaptive threshold controller.
    ///
    /// `total_us` is the collection's total work (local mode) or its whole
    /// elapsed cycle (shared mode); `now` is when it completed. The first
    /// sample only records the timestamp: it has no interval to compare
    /// against. Stress mode and an explicit `HYDRO_GC_THRESHOLD` skip
    /// adaptation entirely, as does a sample shorter than 1 ms.
    fn record_collection_timing(&mut self, total_us: u64, now: Instant) {
        let Some(previous) = self.last_collection_at.replace(now) else {
            return;
        };
        if !self.adaptive || self.stress {
            return;
        }
        let interval_us = micros(now.saturating_duration_since(previous));
        if interval_us < MIN_ADAPTIVE_INTERVAL_US {
            return;
        }
        self.adaptive_samples = self.adaptive_samples.saturating_add(1);
        self.threshold = adapt_threshold(
            self.threshold,
            self.min_threshold,
            self.max_threshold,
            self.target_overhead_percent,
            total_us,
            interval_us,
        );
        self.refresh_object_limit();
    }

    /// Whether a collection is due. Growth since the last collection keeps
    /// the trigger meaningful when the live set itself is larger than the
    /// configured threshold; `HYDRO_GC_STRESS` still collects every time.
    ///
    /// The object count says nothing about what the objects own, so the trigger
    /// also fires on growth of [`super::external::bytes`] (large buffers, fiber
    /// stacks) since the last collection. The live bytes observed at that
    /// collection are the base; the growth allowance is at least the fixed
    /// 64 MiB floor and at least 25% of a larger live baseline, so collection
    /// sizes stay geometric without a retained baseline doubling enough to
    /// overshoot a bounded memory ceiling.
    #[inline]
    fn collection_due(&mut self) -> bool {
        self.stress
            || self.objects.len() > self.last_collection_objects.saturating_add(self.threshold)
            || self.external_overdue()
    }

    /// External growth alone first asks for a collection at the next safepoint
    /// of generated code ([`collect_under_pressure`]): one that an allocation
    /// starts has to keep the last [`RECENT_ROOTS`] objects, and those may be
    /// what holds the memory. Only when another step is used up before such a
    /// safepoint does the allocation collect itself.
    fn external_overdue(&mut self) -> bool {
        let bytes = super::external::bytes();
        if bytes <= self.external_limit {
            return false;
        }
        if EXTERNAL_PRESSURE.swap(true, Ordering::Relaxed) {
            return true;
        }
        self.external_limit =
            bytes.saturating_add(Self::external_growth(self.last_collection_external_bytes));
        false
    }

    /// Whether [`HeapState::collection_due`] would be true after registering
    /// one more object. Matches the policy check exactly with the registry
    /// length incremented, letting the hot allocation path rule out a
    /// collection before mutating the heap.
    #[inline(always)]
    fn collection_due_after_one(&self) -> bool {
        self.stress
            || self.objects.len() >= self.object_limit
            || super::external::bytes() > self.external_limit
    }

    /// Releases every registered object and clears the registry.
    ///
    /// The cells go back to [`ObjectPool`]'s free list, so the slabs survive
    /// (`hydro_runtime_init` may be called again in the same process) and the
    /// next allocation reuses them. Only `ObjectPool`'s `Drop` returns the
    /// slabs to the system allocator.
    fn free_all(&mut self) {
        for &obj in &self.objects {
            // SAFETY: every registered pointer came from `ObjectPool::allocate`
            // in `register_box`, is owned by this registry and is released
            // exactly once here. `release` drops only Rust-owned payloads
            // (`String`, `Vec`, `Box<IterState>`); it never touches other
            // Hydro objects.
            unsafe { self.pool.release(obj) };
        }
        self.objects.clear();
        self.addresses.clear();
        self.last_collection_objects = 0;
        self.last_collection_external_bytes = super::external::bytes();
        self.refresh_external_limit();
        self.objects.shrink_to_fit();
        self.addresses.shrink_to_fit();
        self.refresh_config();
    }
}

thread_local! {
    static HEAP: RefCell<HeapState> = RefCell::new(HeapState::new());
    /// Python-visible identity of this OS thread. `0` means "not assigned
    /// yet"; the first thread that asks becomes the main thread (id 1).
    static THREAD_ID: Cell<i64> = const { Cell::new(0) };
}

/// Returns the calling thread's local heap cell address.
///
/// SAFETY: `HEAP` is a `thread_local!` static whose address stays stable for
/// the whole lifetime of the calling thread; the pointer is only used on that
/// thread inside a lexical scope shorter than the thread, and `RefCell` still
/// enforces borrow rules.
#[inline(always)]
fn heap_cell_ptr() -> *const std::cell::RefCell<HeapState> {
    HEAP.with(|cell| cell as *const std::cell::RefCell<HeapState>)
}

/// Set once the process switches to the shared heap. From then on every
/// allocation, registration and collection goes through [`GLOBAL`].
static SHARED: AtomicBool = AtomicBool::new(false);

/// Number of live threads using the shared heap, including the main thread.
/// Starts at 1 (main). Incremented before a new thread starts and decremented
/// when it exits.
static ACTIVE_THREADS: AtomicUsize = AtomicUsize::new(1);

/// Next Python-visible thread id; id 1 is reserved for the main thread.
static NEXT_THREAD_ID: AtomicI64 = AtomicI64::new(2);

/// The process-wide heap used after [`enable_shared`].
///
/// # Invariants
///
/// * The registry owns every `*mut HydroObj` it contains; each pointer was
///   handed out by this heap's [`ObjectPool`] and is released through it
///   exactly once, either by [`HeapState::free_all`] or by a sweep.
/// * `enable_shared` moves the calling thread's pool ownership into this heap
///   ([`ObjectPool::absorb`]), so no thread-local pool ever frees a slab that
///   still holds a shared object.
/// * All access is serialized by the mutex: allocation, registration,
///   collection and migration never overlap, so the runtime itself never
///   holds two mutable aliases of an object.
/// * No user code runs while the mutex is held. Blocking operations (thread
///   join, lock acquisition, `time.sleep`) never take it.
/// * `HydroObj` payloads are `Send`; user code may still mutate a shared
///   container from two threads without a lock, which is a data race by
///   design (documented at the `_thread` module) and the programmer's
///   responsibility.
///
/// `HeapState` only needs `Send`; sharing is provided by the enclosing
/// `Mutex<HeapState>`, which is `Sync` and serialises every access.
unsafe impl Send for HeapState {}

static GLOBAL: LazyLock<Mutex<HeapState>> = LazyLock::new(|| Mutex::new(HeapState::new()));

// Colours, graph lock and write barriers

/// Not yet reached by the marker: swept when a collection ends.
pub(crate) const WHITE: u8 = 0;
/// Reached but not traced: queued on the worklist.
pub(crate) const GREY: u8 = 1;
/// Reached and traced: its children are marked. Edges inserted afterwards are
/// published by the insertion barrier, which marks only the new child.
pub(crate) const BLACK: u8 = 2;

/// Serialises container payload mutation against the marker.
///
/// Held by the [`crate::value`] container guards across the whole mutation
/// and by [`trace`] across the traversal and black transition of one object.
/// Never acquired while the registry or heap lock is held, and never held
/// across a blocking operation or a safepoint.
static GRAPH_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

// Per-thread nesting depth of [`GRAPH_LOCK`].
//
// The graph lock is taken across user code (a container mutation may run a
// user `__eq__`), and that code can re-enter the collector through
// [`crate::value`] container accessors. A plain [`Mutex`] is not reentrant,
// so the outermost acquisition owns the mutex and nested ones only record
// that this thread already holds it.
std::thread_local! {
    static GRAPH_LOCK_DEPTH: Cell<usize> = const { Cell::new(0) };
    // The real guard lives here, not in a particular `GraphLockGuard`, so an
    // out-of-order drop cannot release the mutex while a nested holder on the
    // same thread is still alive. The last drop (depth reaches 0) clears it.
    static GRAPH_LOCK_OWNER: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) };
}

/// Reentrant handle to the graph lock, returned by [`graph_lock`].
///
/// Every acquisition increments a per-thread depth; the outermost one takes
/// the real [`MutexGuard`] and parks it in thread-local storage until the
/// depth returns to zero.
pub(crate) struct GraphLockGuard {
    _private: (),
}

impl Drop for GraphLockGuard {
    fn drop(&mut self) {
        let remaining = GRAPH_LOCK_DEPTH.with(|depth| {
            let remaining = depth.get().saturating_sub(1);
            depth.set(remaining);
            remaining
        });
        if remaining == 0 {
            GRAPH_LOCK_OWNER.with(|owner| {
                let guard = owner.borrow_mut().take();
                drop(guard);
            });
        }
    }
}

/// Locks the graph, ignoring poisoning: a panic in user code must not leave
/// the collector or a container mutator permanently locked out.
///
/// Reentrant on the calling thread: the outermost call takes [`GRAPH_LOCK`],
/// nested calls only increase the depth, and only the outermost drop releases
/// the mutex for other threads.
pub(crate) fn graph_lock() -> GraphLockGuard {
    let depth = GRAPH_LOCK_DEPTH.get();
    if depth == 0 {
        let guard = GRAPH_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        GRAPH_LOCK_OWNER.with(|owner| {
            *owner.borrow_mut() = Some(guard);
        });
        GRAPH_LOCK_DEPTH.set(1);
    } else {
        GRAPH_LOCK_DEPTH.set(depth + 1);
    }
    GraphLockGuard { _private: () }
}

/// Whether the calling thread holds [`GRAPH_LOCK`].
///
/// Such a thread must neither park nor collect: every other thread that waits
/// for the lock is running, not parked, so a collection would wait for it
/// forever. The holder parks at its first safepoint after the release.
fn holds_graph_lock() -> bool {
    GRAPH_LOCK_DEPTH.get() > 0
}

/// Set while a shared-mode collection is marking. Allocations are born grey
/// and container mutations publish insertion barriers only while this is set.
static MARKING: AtomicBool = AtomicBool::new(false);

/// Whether a shared collection is marking. A thread that was stopped for the
/// start of the marking observes it on its next check.
#[inline(always)]
pub(crate) fn marking() -> bool {
    MARKING.load(Ordering::Acquire)
}

// Weak references
//
// A weak reference is an ordinary Python object (`ReferenceType` is a native
// class, so the reference itself is a normal instance) whose target lives in
// this side table, never in a payload edge. The collector therefore never
// traces a weak target: a reference reachable on its own cannot keep its
// target alive.
//
// The table is authoritative for three questions:
//
// * did the target survive the last collection (`target != 0`),
// * does a live reference to a target exist (`getweakrefcount`/`getweakrefs`),
// * may a resolving call return the target (`weakref_target`),
// * and what hash was cached for the reference (`weakref_cached_hash`).
//
// Entries are pruned and targets cleared while the world is stopped at the
// end of marking (shared mode) or after the mark phase (local mode), before
// any white cell is released. Resolution after that point is safe: an entry
// whose target is still recorded refers to an object this cycle keeps.
//
// Lock order: `WEAK` before the `GLOBAL` heap mutex. No path takes `GLOBAL`
// first and then `WEAK`, and `WEAK` is never held while calling user code or
// while dropping a payload.
struct WeakEntry {
    /// Raw target cell address, or `0` after the target was collected.
    target: usize,
    /// Tagged callback value, or `NONE`. The callback is a strong edge held by
    /// the reference object (stored both here and in its `__callback__`
    /// attribute) and is taken out exactly once when the target is cleared.
    callback: i64,
    /// Raw (untagged) hash cached by the first `hash(reference)` call, or
    /// `None`.
    ///
    /// CPython caches a weak reference's hash when it is first computed and
    /// keeps returning it after the referent dies, which is what lets a
    /// mapping keyed by weak references delete the dead key (for example
    /// `WeakKeyDictionary`'s removal callback). A reference that was never
    /// hashed while its target was alive cannot be hashed after the target is
    /// cleared. The value is stored unboxed, exactly like CPython's
    /// `Py_hash_t`, so the side table never owns a collectable integer.
    hash: Option<i64>,
    /// Whether the owning reference belongs to the process-wide (shared) heap.
    shared: bool,
}

/// One weakref callback waiting to run outside every GC lock.
struct PendingWeakCallback {
    /// Tagged reference object passed to the callback.
    reference: i64,
    /// Tagged callable.
    callback: i64,
    /// Token of the thread that queued it. Callbacks run on that thread, which
    /// owns any private heap the reference belongs to.
    owner: u64,
}

#[derive(Default)]
struct WeakState {
    /// Weak references by their own cell address.
    refs: AddressMap<WeakEntry>,
    /// Conservative "keep this reference object alive" pins, installed by
    /// `getweakrefs` while it materialises its result list and by queued
    /// callbacks until they have run. Pins are marked as roots by every
    /// collection and released by [`weakrefs_unpin`]/the callback runner.
    pins: AddressMap<usize>,
    /// Callbacks whose targets were cleared and that have not run yet.
    pending: Vec<PendingWeakCallback>,
}

static WEAK: LazyLock<Mutex<WeakState>> = LazyLock::new(|| Mutex::new(WeakState::default()));

/// Number of queued weakref callbacks, readable on the safepoint fast path.
static PENDING_WEAK_CALLBACKS: AtomicUsize = AtomicUsize::new(0);

/// Set once any weak reference with a callback exists. Instance tracing only
/// consults the weak table for the callback edge while this is set.
static WEAK_CALLBACKS_EXIST: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Re-entrancy guard: a callback may allocate and reach a safepoint, which
    /// must not start a nested callback drain.
    static RUNNING_WEAK_CALLBACKS: Cell<bool> = const { Cell::new(false) };
}

/// Set once the shared collector's final rescan has frozen the weak table for
/// the current cycle. Cleared when the cycle completes.
static WEAK_FROZEN: AtomicBool = AtomicBool::new(false);

/// Set when the shared sweep has partitioned the registry. From then on a
/// cell's colour is no longer a liveness signal (survivors are reset to white
/// immediately); registry membership is.
static WEAK_PARTITIONED: AtomicBool = AtomicBool::new(false);

fn lock_weak() -> MutexGuard<'static, WeakState> {
    WEAK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Addresses of grey objects whose children still have to be traced.
///
/// Pushed by root marking, by [`write_barrier_edge`] and by allocation.
/// Popped without holding any other lock, so a marker never holds the
/// worklist while it takes the graph lock.
///
/// Used by the process-wide collector. Single-threaded (local-heap)
/// collections use the thread-local `LOCAL_WORKLIST` instead: the runtime unit
/// tests run in parallel threads, and a shared worklist would let one test
/// trace (and then free) objects owned by another test's heap.
static WORKLIST: LazyLock<Mutex<Vec<usize>>> = LazyLock::new(|| Mutex::new(Vec::new()));

thread_local! {
    /// Worklist of a collection over this thread's private heap.
    static LOCAL_WORKLIST: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

fn lock_worklist() -> MutexGuard<'static, Vec<usize>> {
    WORKLIST
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Queues one object for tracing on the worklist of the running collection.
///
/// While `MARKING` is set the collector owns the process-wide worklist;
/// otherwise only the calling thread can be collecting, so its private
/// worklist is used.
fn push_work(addr: usize) {
    if MARKING.load(Ordering::Acquire) {
        lock_worklist().push(addr);
    } else {
        LOCAL_WORKLIST.with(|worklist| worklist.borrow_mut().push(addr));
    }
}

/// Pops one queued object, or `None` when the active worklist is empty.
///
/// The worklist lock is released before this returns, so the caller traces
/// the object without holding it.
fn pop_work() -> Option<usize> {
    if MARKING.load(Ordering::Acquire) {
        let mut worklist = lock_worklist();
        worklist.pop()
    } else {
        LOCAL_WORKLIST.with(|worklist| worklist.borrow_mut().pop())
    }
}

/// Empties the process-wide worklist (start/abort of a shared collection).
fn clear_worklist() {
    lock_worklist().clear();
}

/// Empties this thread's private worklist.
fn clear_local_worklist() {
    LOCAL_WORKLIST.with(|worklist| worklist.borrow_mut().clear());
}

/// Moves a white object to grey without queueing it.
///
/// Returns `true` when this call performed the transition; the caller then
/// owes the object exactly one worklist push. Splitting the colour change from
/// the push lets [`register_box_locked`] queue a freshly registered object
/// after it released the heap lock, so the two hottest mutexes are never held
/// at the same time.
#[inline]
fn mark_grey_unqueued(addr: usize) -> bool {
    // SAFETY: callers only pass addresses of live registered objects (roots
    // validated against the address index, children read from live payloads,
    // fresh allocations). No object is freed while marking is in progress.
    unsafe {
        (&*(addr as *const HydroObj))
            .marked
            .compare_exchange(WHITE, GREY, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Moves a white object to grey and queues it. Idempotent: grey and black
/// objects are left alone.
fn mark_grey(addr: usize) {
    if mark_grey_unqueued(addr) {
        push_work(addr);
    }
}

/// Records that an object's children have been traced.
fn mark_black(addr: usize) {
    // SAFETY: as `mark_grey`; the object is still live.
    unsafe {
        (*(addr as *const HydroObj))
            .marked
            .store(BLACK, Ordering::Release);
    }
}

/// Insertion barrier: publishes a newly stored graph edge `parent -> child`.
///
/// Called *after* `child` was stored into `parent`'s payload. If marking is
/// running and `parent` is already non-white (grey or black), `child` is
/// marked grey and queued. Inline attribute slots and generic table writes
/// release their locks before `mark_black`, so the barrier must also queue
/// grey parents: the mutation may land after a grey parent's trace has
/// already scanned that slot or table.
///
/// A white parent needs no barrier: its pending traversal observes the new
/// child.
///
/// Takes no heap or registry lock.
#[inline]
pub(crate) fn write_barrier_edge(parent: i64, child: i64) {
    if !MARKING.load(Ordering::Acquire) {
        return;
    }
    write_barrier_edge_slow(parent, child);
}

/// Cold half of [`write_barrier_edge`]: only reached while a concurrent mark
/// is running, kept out of line so the common non-marking insertion path
/// stays tiny.
#[inline(never)]
fn write_barrier_edge_slow(parent: i64, child: i64) {
    if parent & crate::value::TAG_MASK != crate::value::TAG_HEAP
        || child & crate::value::TAG_MASK != crate::value::TAG_HEAP
    {
        return;
    }
    let addr = (parent & !crate::value::TAG_MASK) as usize;
    let child_addr = (child & !crate::value::TAG_MASK) as usize;
    if addr == 0 || child_addr == 0 {
        return;
    }
    // SAFETY: the parent is a live heap object owned by the mutator (the
    // collector only sweeps while every other thread is parked).
    unsafe {
        let obj = &*(addr as *const HydroObj);
        if obj.marked.load(Ordering::Acquire) != WHITE {
            mark_grey(child_addr);
        }
    }
}

/// Marks a tagged child value of a traced container.
///
/// Child values come from the program and are valid tagged heap pointers, so
/// no membership test against the address index is needed (unlike the
/// conservative stack scan).
fn mark_value(value: i64) {
    if value & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return;
    }
    let addr = (value & !crate::value::TAG_MASK) as usize;
    if addr == 0 {
        return;
    }
    mark_grey(addr);
}

/// Traces the GC-visible children of one frame record and its `f_back` chain.
///
/// A frame record's locals snapshot and trace callback live in Rust-side state
/// that only this traversal can reach. Used both by a retained `frame` object
/// and by compact traceback log entries holding the `FrameData` before the
/// chain is materialised.
fn mark_frame_record(data: &crate::core::exc::FrameData) {
    let mut current = Some(data);
    while let Some(data) = current {
        let snapshot = *data
            .locals
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(snapshot) = snapshot {
            if snapshot != crate::value::NONE {
                mark_value(snapshot);
            }
        }
        let trace = *data
            .trace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if trace != crate::value::NONE {
            mark_value(trace);
        }
        // Whoever can reach the record can ask for its frame object again and
        // must get the same one.
        let (_, frame) = *data
            .object
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        mark_value(frame);
        current = data.parent.as_deref();
    }
}

/// Marks the frame records retained by an exception's compact traceback log.
fn mark_traceback_log(log: &crate::core::exc::TracebackLog) {
    for entry in log.entries() {
        if let Some(frame) = entry.activation_frame() {
            mark_frame_record(frame);
        }
    }
}

/// Marks every pinned weak-reference object as a root.
///
/// `getweakrefs` pins the references it is about to place in a result list:
/// those references are only reachable from this side table while the list is
/// being built (the Rust `Vec` holding them is invisible to a conservative
/// scan), so the current collection must keep them. `addresses` restricts the
/// mark to the heap the collector is tracing, which matters for the parallel
/// unit tests that each own a private heap.
fn mark_weak_pins(addresses: &AddressSet) {
    let weak = lock_weak();
    for &addr in weak.pins.keys() {
        if addresses.contains(&addr) {
            mark_grey(addr);
        }
    }
    // A queued callback keeps its callable alive until it has run, even if the
    // reference object was dropped from the table in the same clear pass.
    for item in &weak.pending {
        if item.callback & crate::value::TAG_MASK == crate::value::TAG_HEAP {
            let callback_addr = (item.callback & !crate::value::TAG_MASK) as usize;
            if addresses.contains(&callback_addr) {
                mark_grey(callback_addr);
            }
        }
    }
}

/// Whether `target` supports weak references.
///
/// Mirrors CPython's weakref-able set for the value kinds this runtime has:
/// class instances, classes, functions and modules. Built-in containers,
/// strings and numbers are not weak-referenceable and are rejected by the
/// module with a `TypeError`.
pub(crate) fn weakref_supported(target: i64) -> bool {
    if target & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return false;
    }
    let addr = (target & !crate::value::TAG_MASK) as usize;
    if addr == 0 {
        return false;
    }
    // SAFETY: tagged heap address handed out by this allocator. Callers pass
    // values produced by the runtime, which the collector keeps alive while
    // they are reachable from the module argument buffer.
    let obj = unsafe { object_at(addr) };
    matches!(
        obj.data_ref(),
        ObjDataRef::Instance(_)
            | ObjDataRef::Class(_)
            | ObjDataRef::Function(_)
            | ObjDataRef::ExtFunction(_)
            | ObjDataRef::Module(_)
            // CPython makes generators/coroutines/async generators weak
            // referenceable (PEP 342; `test_genexps` proxies a generator),
            // and code objects gained `__weakref__` in 3.12.
            | ObjDataRef::Fiber(_)
            | ObjDataRef::Code(_)
            // Exception instances are ordinary weak-referenceable objects.
            | ObjDataRef::ExcInstance(_)
            // CPython's `memoryview` supports weak references; `test_memoryio`
            // uses one to observe that a released buffer is collected.
            | ObjDataRef::MemoryView(_)
    )
}

/// Borrows a heap object from a raw address known to belong to this runtime.
///
/// # Safety
///
/// `addr` must be a live registered cell address.
unsafe fn object_at(addr: usize) -> &'static HydroObj {
    &*(addr as *const HydroObj)
}

/// The target to record for a reference created while the shared weak table is
/// frozen (the sweep window).
///
/// Production: a target that is no longer live is dead, so the reference is
/// recorded as already cleared. Unit tests may own a private heap even when
/// another test has enabled shared mode, so an address outside the shared
/// registry is left alone there.
fn frozen_registration_target(target_addr: usize) -> usize {
    let heap = lock_global();
    let registered = heap.addresses.contains(&target_addr);
    if !registered {
        // Production: the address was already removed by the partition, so
        // it is dead. Unit tests may own a private heap even when another
        // test has enabled shared mode, so leave such an address alone.
        #[cfg(test)]
        return target_addr;
        #[cfg(not(test))]
        return 0;
    }
    // After the partition, every remaining address belongs to a survivor or
    // an object allocated during the sweep; colours were reset to white.
    if WEAK_PARTITIONED.load(Ordering::Acquire) {
        return target_addr;
    }
    // Before the partition the rescan colours are authoritative.
    // SAFETY: registered objects are live until the sweep releases them; the
    // heap lock keeps the registry stable.
    if unsafe { object_at(target_addr).marked.load(Ordering::Acquire) != WHITE } {
        target_addr
    } else {
        0
    }
}

/// Whether a tagged value is a registered object of the active heap.
#[allow(dead_code)] // Production-only weak-resolution check; unit tests use private heaps.
fn registered_object(addr: usize) -> bool {
    if addr == 0 {
        return false;
    }
    if shared() {
        lock_global().addresses.contains(&addr)
    } else {
        HEAP.with(|cell| cell.borrow().addresses.contains(&addr))
    }
}

/// Whether the tagged value `v` is still a live class object of the active
/// heap.
///
/// Test-only assertion helper for Rust-side class caches. Production hits are
/// validated with [`is_registered_class_named`], which additionally rejects a
/// recycled cell holding a *different* class.
///
/// Never dereferences a cell that is not registered: a stale address is
/// rejected by the address-set test first.
#[cfg(test)]
pub(crate) fn is_registered_class_value(v: i64) -> bool {
    with_registered_class(v, |_| ()).is_some()
}

/// Whether `v` is a live class object named `name`.
///
/// A stricter form of `is_registered_class_value` for caches keyed by a
/// Python-visible name: a cell recycled into a *different* class is rejected
/// instead of being returned under the cached name.
pub(crate) fn is_registered_class_named(v: i64, name: &str) -> bool {
    with_registered_class(v, |state| state.name.as_str() == name).unwrap_or(false)
}

/// Runs `check` on the class state of tagged value `v` under the heap lock.
///
/// Returns `None` when `v` is not a registered class. The lock keeps the cell
/// alive for the duration of `check`, so the borrowed state is never read
/// after a concurrent sweep could have released it.
fn with_registered_class<R>(
    v: i64,
    check: impl FnOnce(&crate::value::ClassState) -> R,
) -> Option<R> {
    if v & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return None;
    }
    let addr = (v & !crate::value::TAG_MASK) as usize;
    if addr == 0 {
        return None;
    }
    let inspect = |addresses: &AddressSet| {
        if !addresses.contains(&addr) {
            return None;
        }
        // SAFETY: the address is registered and the caller holds the heap
        // lock, which keeps the cell alive for this check.
        let obj = unsafe { object_at(addr) };
        match obj.data_ref() {
            ObjDataRef::Class(state) => Some(check(state)),
            _ => None,
        }
    };
    if shared() {
        let heap = lock_global();
        inspect(&heap.addresses)
    } else {
        HEAP.with(|cell| inspect(&cell.borrow().addresses))
    }
}

/// Records `reference` as a weak reference to `target` with no callback.
#[allow(dead_code)] // Convenience wrapper retained for tests/embedding.
pub(crate) fn weakref_register(reference: i64, target: i64) -> bool {
    weakref_register_with_callback(reference, target, crate::value::NONE)
}

/// Records `reference` as a weak reference to `target` with `callback`.
///
/// Both values must be tagged heap pointers; the caller (the `_weakref`
/// module) validates that `target` is weak-referenceable and reports the
/// Python-level `TypeError`. The callback is a strong edge owned by the
/// reference object; it is invoked exactly once if the target is collected.
/// `NONE` means no callback. Returns `false` for a malformed pair or a
/// reference that already died. During the sweep phase of a collection, a
/// target that lost the final rescan is recorded as already dead instead of
/// leaving a dangling address in the table.
pub(crate) fn weakref_register_with_callback(reference: i64, target: i64, callback: i64) -> bool {
    if reference & crate::value::TAG_MASK != crate::value::TAG_HEAP
        || target & crate::value::TAG_MASK != crate::value::TAG_HEAP
    {
        return false;
    }
    let ref_addr = (reference & !crate::value::TAG_MASK) as usize;
    let target_addr = (target & !crate::value::TAG_MASK) as usize;
    if ref_addr == 0 || target_addr == 0 || ref_addr == target_addr {
        return false;
    }
    let mut weak = lock_weak();
    // `MARKING && WEAK_FROZEN` is the sweep window: the final rescan chose the
    // survivors and a white target will be freed. Such a reference resolves to
    // `None` immediately rather than to a dangling address.
    let target_addr = if MARKING.load(Ordering::Acquire) && WEAK_FROZEN.load(Ordering::Acquire) {
        frozen_registration_target(target_addr)
    } else {
        target_addr
    };
    weak.refs.insert(
        ref_addr,
        WeakEntry {
            target: target_addr,
            callback,
            hash: None,
            shared: shared(),
        },
    );
    if callback != crate::value::NONE {
        WEAK_CALLBACKS_EXIST.store(true, Ordering::Release);
        // Publication barrier for the strong callback edge: when the
        // reference is already black, a collection in progress has traced it
        // and would otherwise miss the newly armed callback. Marking is
        // idempotent; the final rescan/partition keeps the grey callback.
        if MARKING.load(Ordering::Acquire) {
            mark_value(callback);
        }
    }
    true
}

/// Takes the callback out of an entry, if one is still armed.
fn take_callback(entry: &mut WeakEntry) -> i64 {
    if entry.callback == crate::value::NONE {
        crate::value::NONE
    } else {
        std::mem::replace(&mut entry.callback, crate::value::NONE)
    }
}

/// Drops the callback of a reference its only owner has just discarded.
///
/// CPython frees such a reference at once, so its callback never runs. Here it
/// would otherwise be called when the target dies later.
pub(crate) fn weakref_disarm(reference: i64) {
    let ref_addr = (reference & !crate::value::TAG_MASK) as usize;
    if let Some(entry) = lock_weak().refs.get_mut(&ref_addr) {
        entry.callback = crate::value::NONE;
    }
}

/// Queues a cleared reference's callback and pins the reference until it runs.
///
/// The caller holds `WEAK`. The reference object may itself be otherwise
/// unreachable in this cycle (its target died), so the pin and the caller's
/// explicit `mark_grey` keep it (and the callback edge) alive.
fn queue_weakref_callback(weak: &mut WeakState, ref_addr: usize, callback: i64) {
    *weak.pins.entry(ref_addr).or_insert(0) += 1;
    weak.pending.push(PendingWeakCallback {
        reference: (ref_addr as i64) | crate::value::TAG_HEAP,
        callback,
        owner: current_gc_token(),
    });
    PENDING_WEAK_CALLBACKS.fetch_add(1, Ordering::AcqRel);
    WEAK_CALLBACKS_EXIST.store(true, Ordering::Release);
    // The callback is also a root through the pending queue (in addition to
    // the reference's side edge): this keeps it alive for a collection that
    // runs before the callback is drained.
    mark_value(callback);
}

/// Marks the callback stored for a weak-reference instance, if any.
///
/// The callback is a strong edge of the reference object. It is normally also
/// present in `__callback__`, but keeping the side table authoritative means a
/// user overwriting that attribute cannot make the collector free a callback
/// that is still armed.
fn mark_weakref_callback(addr: usize) {
    if !WEAK_CALLBACKS_EXIST.load(Ordering::Acquire) {
        return;
    }
    let weak = lock_weak();
    if let Some(entry) = weak.refs.get(&addr) {
        if entry.callback != crate::value::NONE {
            mark_value(entry.callback);
        }
    }
}

/// The target recorded for `reference`, without resolving it.
///
/// `None` means the value is not a registered weak reference; `Some(NONE)`
/// means the reference has been cleared (its target was collected).
pub(crate) fn weakref_target_raw(reference: i64) -> Option<i64> {
    if reference & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return None;
    }
    let ref_addr = (reference & !crate::value::TAG_MASK) as usize;
    if ref_addr == 0 {
        return None;
    }
    let weak = lock_weak();
    let entry = weak.refs.get(&ref_addr)?;
    Some(if entry.target == 0 {
        crate::value::NONE
    } else {
        (entry.target as i64) | crate::value::TAG_HEAP
    })
}

/// The raw hash cached on `reference` by an earlier `hash(reference)` call.
///
/// CPython caches a weak reference's hash on first use and keeps returning it
/// after the referent is collected. `None` means the reference is not
/// registered or its hash has never been computed. The value is the unboxed
/// hash; the caller re-encodes it as a Python integer.
pub(crate) fn weakref_cached_hash(reference: i64) -> Option<i64> {
    if reference & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return None;
    }
    let ref_addr = (reference & !crate::value::TAG_MASK) as usize;
    if ref_addr == 0 {
        return None;
    }
    lock_weak().refs.get(&ref_addr).and_then(|entry| entry.hash)
}

/// Records `hash` as the cached raw hash of `reference`.
///
/// The first computation wins, mirroring CPython's `weakref_hash`: a referent
/// whose `__hash__` changes later does not change an already hashed weak
/// reference. Unknown references are ignored.
pub(crate) fn weakref_cache_hash(reference: i64, hash: i64) {
    if reference & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return;
    }
    let ref_addr = (reference & !crate::value::TAG_MASK) as usize;
    if ref_addr == 0 {
        return;
    }
    if let Some(entry) = lock_weak().refs.get_mut(&ref_addr) {
        if entry.hash.is_none() {
            entry.hash = Some(hash);
        }
    }
}

/// Resolves `reference` for a call, exactly like CPython's `weakref.__call__`.
///
/// Returns the target, or `NONE` once it has been collected. During marking
/// the target is marked grey before it is handed out: the caller now holds a
/// strong reference, so the current cycle must keep it (and its children)
/// alive. When no collection is running the target is returned only if it is
/// still registered; the caller's stack roots it before the next collection's
/// final rescan.
pub(crate) fn weakref_target(reference: i64) -> i64 {
    if reference & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return crate::value::NONE;
    }
    let ref_addr = (reference & !crate::value::TAG_MASK) as usize;
    if ref_addr == 0 {
        return crate::value::NONE;
    }
    if MARKING.load(Ordering::Acquire) {
        let weak = lock_weak();
        let Some(entry) = weak.refs.get(&ref_addr) else {
            return crate::value::NONE;
        };
        if entry.target == 0 {
            return crate::value::NONE;
        }
        // While we hold the weak lock the table cannot be frozen. Marking the
        // target here closes the window between "entry says alive" and the
        // sweep that could otherwise free it. Only shared entries belong to
        // the process-wide heap a shared collection is tracing.
        if entry.shared {
            mark_grey(entry.target);
        }
        return (entry.target as i64) | crate::value::TAG_HEAP;
    }
    let target = {
        let weak = lock_weak();
        match weak.refs.get(&ref_addr) {
            Some(entry) if entry.target != 0 => (entry.target as i64) | crate::value::TAG_HEAP,
            _ => return crate::value::NONE,
        }
    };
    let target_addr = (target & !crate::value::TAG_MASK) as usize;
    // Unit tests run every module against private heaps while another test
    // may have switched the process to shared mode; only the production
    // configuration can assume the active registry is authoritative.
    #[cfg(not(test))]
    if !registered_object(target_addr) {
        // The recorded target is gone (for example after an embedding reset
        // that bypassed the collector's weak pass); clear it so this and every
        // later call reports `None`.
        let mut weak = lock_weak();
        if let Some(entry) = weak.refs.get_mut(&ref_addr) {
            if entry.target == target_addr {
                entry.target = 0;
            }
        }
        return crate::value::NONE;
    }
    let _ = target_addr;
    target
}

/// Number of live weak references to `target`.
pub(crate) fn weakref_count(target: i64) -> usize {
    if target & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return 0;
    }
    let target_addr = (target & !crate::value::TAG_MASK) as usize;
    if target_addr == 0 {
        return 0;
    }
    let weak = lock_weak();
    weak.refs
        .values()
        .filter(|entry| entry.target == target_addr)
        .count()
}

/// Tagged weak references whose recorded target is `target`.
///
/// The returned references are pinned until [`weakrefs_unpin`] is called, so
/// the caller can allocate the result list without a collection pruning them.
/// The caller must release the pins on every path.
pub(crate) fn weakrefs_for(target: i64) -> Vec<i64> {
    if target & crate::value::TAG_MASK != crate::value::TAG_HEAP {
        return Vec::new();
    }
    let target_addr = (target & !crate::value::TAG_MASK) as usize;
    if target_addr == 0 {
        return Vec::new();
    }
    let mut weak = lock_weak();
    let candidates: Vec<usize> = weak
        .refs
        .iter()
        .filter_map(|(&ref_addr, entry)| (entry.target == target_addr).then_some(ref_addr))
        .collect();
    let mut refs = Vec::with_capacity(candidates.len());
    for ref_addr in candidates {
        // The table is authoritative for "this reference exists", but a stale
        // entry from a heap that was never swept (embedding reset) must not
        // produce a dangling tagged value. Unit tests may use a private heap
        // while another test has enabled shared mode, so the registry check is
        // production-only.
        #[cfg(not(test))]
        if !registered_object(ref_addr) {
            continue;
        }
        *weak.pins.entry(ref_addr).or_insert(0) += 1;
        refs.push((ref_addr as i64) | crate::value::TAG_HEAP);
    }
    refs
}

/// Releases the pins installed by [`weakrefs_for`] or queued callbacks.
pub(crate) fn weakrefs_unpin(refs: &[i64]) {
    if refs.is_empty() {
        return;
    }
    let mut weak = lock_weak();
    for &reference in refs {
        let addr = (reference & !crate::value::TAG_MASK) as usize;
        if addr == 0 {
            continue;
        }
        let remove = match weak.pins.get_mut(&addr) {
            Some(count) if *count > 1 => {
                *count -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };
        if remove {
            weak.pins.remove(&addr);
        }
    }
}

/// Whether any weakref callback is queued.
#[inline(always)]
pub(crate) fn weakref_callbacks_pending() -> bool {
    PENDING_WEAK_CALLBACKS.load(Ordering::Acquire) != 0
}

/// Runs queued weakref callbacks for the calling thread.
///
/// Called from safepoints and after an explicit collection: both are points
/// where no GC lock is held and the caller's live values are describable by
/// the collector. Each callback is popped under the weak lock, then invoked
/// with no lock held. The reference object stays pinned (and, for references
/// that would otherwise be collected in this cycle, grey) until the callback
/// returns. A raising callback is reported like CPython's unraisable output
/// and cleared, leaving no pending exception for the mutator.
pub(crate) fn run_pending_weakref_callbacks() {
    if !weakref_callbacks_pending() {
        return;
    }
    if RUNNING_WEAK_CALLBACKS.with(Cell::get) {
        // A callback allocated and reached a safepoint: the outer drain will
        // keep going once it returns.
        return;
    }
    RUNNING_WEAK_CALLBACKS.with(|running| running.set(true));
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            RUNNING_WEAK_CALLBACKS.with(|running| running.set(false));
        }
    }
    let _guard = ResetGuard;

    let owner = current_gc_token();
    loop {
        let item = {
            let mut weak = lock_weak();
            let Some(position) = weak.pending.iter().position(|item| item.owner == owner) else {
                break;
            };
            let item = weak.pending.remove(position);
            PENDING_WEAK_CALLBACKS.fetch_sub(1, Ordering::AcqRel);
            item
        };
        let argument = [item.reference];
        crate::builtins::call(item.callback, 1, argument.as_ptr());
        if exc::pending() {
            // CPython reports a raising weakref callback through
            // `sys.unraisablehook` (the reference is `UnraisableHookArgs.object`),
            // not on a private stderr channel.
            exc::report_unraisable(exc::pending_value(), item.reference, "weakref callback");
        }
        weakrefs_unpin(&[item.reference]);
    }
}

/// One finalizer invocation waiting to run outside every GC lock.
struct PendingFinalizer {
    /// Tagged instance the method is called on, or the tagged generator that
    /// still owes its `finally` blocks a run.
    instance: i64,
    /// Token of the thread that owns the heap the instance was found in.
    owner: u64,
    /// Whether the instance belongs to the process-wide (shared) heap. Only
    /// the owner thread runs a private-heap finalizer; a shared one may be
    /// run by whichever thread drains the queue.
    shared: bool,
    /// Whether the receiver is an unreachable generator finalized with
    /// `close()` semantics instead of a `__del__` method.
    fiber: bool,
}

impl PendingFinalizer {
    /// Cell address of the instance.
    fn addr(&self) -> usize {
        (self.instance & !TAG_MASK) as usize
    }
}

/// Takes a drain's batch pins down when the drain ends, including on unwind.
///
/// The drain removes each pin as it finishes; this guard keeps the global
/// bookkeeping consistent if the runtime panics between two finalizers (a
/// leaked pin would keep a receiver alive forever).
struct DrainPins(Vec<i64>);

impl Drop for DrainPins {
    fn drop(&mut self) {
        let mut state = lock_finalizers();
        if self.0.len() <= 8 {
            for &instance in &self.0 {
                if let Some(position) = state.draining.iter().position(|&value| value == instance) {
                    state.draining.swap_remove(position);
                }
            }
            return;
        }
        // A large batch (many abandoned async generators at once) removed its
        // pins with one linear search each, quadratic in the batch size. Count
        // the pins to release and drop that many matching entries in one
        // pass; a value pinned twice by different holders keeps its other pin.
        let mut release: HashMap<i64, usize> = HashMap::with_capacity(self.0.len());
        for &instance in &self.0 {
            *release.entry(instance).or_insert(0) += 1;
        }
        state.draining.retain(|value| match release.get_mut(value) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        });
    }
}

/// Bookkeeping for one instance whose `__del__` was queued.
struct FinalizerRecord {
    /// Thread that owned the heap the address belongs to.
    owner: u64,
    /// Whether the address belongs to the process-wide (shared) heap.
    shared: bool,
    /// Whether the method has been called (or is being called right now).
    ran: bool,
    /// Whether weak references to the instance are cleared *before* its
    /// finalizer runs.
    ///
    /// CPython clears weak references to cyclic garbage during the collection
    /// that finalizes it, so a resurrecting finalizer cannot make such a
    /// reference resolve again. An acyclic unreachable object, in contrast,
    /// is freed by reference counting in CPython: its weak references stay
    /// armed while `__del__` runs and survive a resurrection. This flag marks
    /// the former (cyclic) case; an acyclic queued finalizer keeps its weak
    /// references until the finalizer has run and the settling collection
    /// decides whether the receiver was resurrected.
    clear_weak: bool,
}

/// Process-wide finalizer queue and the exactly-once bookkeeping.
///
/// Entries are keyed by cell address and dropped when the pool reclaims the
/// cell (see [`forget_finalized_local`]/[`forget_finalized_shared`]), so a
/// reused address is finalizable again while a live one is never finalized
/// twice.
#[derive(Default)]
struct FinalizerState {
    /// Finalizers waiting to run.
    pending: Vec<PendingFinalizer>,
    /// Receivers of every drain currently in progress (any thread).
    ///
    /// The whole batch is pinned, not only the receiver being called: CPython
    /// finalizes a collection's unreachable set as one batch and keeps every
    /// peer intact while the others run, so `__del__` may walk the chain it
    /// belongs to (PEP 442). A collection nested inside a finalizer (the body
    /// allocates, or calls `gc.collect()`) must not reclaim a peer whose
    /// finalizer has already run but which a later one still reads —
    /// `test_finalization`'s chained receivers read their neighbours'
    /// attributes in `check_sanity`.
    draining: Vec<i64>,
    /// Every instance whose `__del__` was queued or has run.
    tracked: AddressMap<FinalizerRecord>,
}

/// Queued finalizers, protecting [`FinalizerState`].
static FINALIZERS: LazyLock<Mutex<FinalizerState>> =
    LazyLock::new(|| Mutex::new(FinalizerState::default()));

/// Number of queued finalizers, readable on the safepoint fast path.
static PENDING_FINALIZERS: AtomicUsize = AtomicUsize::new(0);

/// Number of entries in [`FinalizerState::tracked`], readable without the
/// lock on the sweep fast path.
static TRACKED_FINALIZERS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Re-entrancy guard: `__del__` may allocate and reach a safepoint, which
    /// must not start a nested finalizer drain.
    static RUNNING_FINALIZERS: Cell<bool> = const { Cell::new(false) };
}

thread_local! {
    /// Re-entrancy guard for the follow-up collection an explicit generator
    /// `close()` runs after releasing its frame storage. A finalizer or
    /// weakref callback reached from that collection may close another
    /// generator; it must not start a nested collection from inside it.
    static CLOSE_COLLECTING: Cell<bool> = const { Cell::new(false) };
}

fn lock_finalizers() -> MutexGuard<'static, FinalizerState> {
    FINALIZERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether any finalizer (`__del__` call or generator close) is queued.
#[inline(always)]
pub(crate) fn finalizers_pending() -> bool {
    PENDING_FINALIZERS.load(Ordering::Acquire) != 0
}

/// Whether `value` is a heap instance whose `__del__` has run (or is running
/// right now).
///
/// Backs `gc.is_finalized`: an instance queued but not yet called is still
/// reported as not finalized, matching CPython's meaning of the flag.
pub(crate) fn is_finalized(value: i64) -> bool {
    if value & TAG_MASK != TAG_HEAP {
        return false;
    }
    let addr = (value & !TAG_MASK) as usize;
    if addr == 0 {
        return false;
    }
    lock_finalizers()
        .tracked
        .get(&addr)
        .is_some_and(|record| record.ran)
}

/// Borrows `addr` as a class-instance value, or `None` for every other kind.
///
/// # Safety
///
/// `addr` must be a live registered cell address.
unsafe fn instance_at(addr: usize) -> Option<i64> {
    // SAFETY: the caller guarantees a live registered cell.
    if unsafe { object_at(addr) }.kind != crate::value::KIND_INSTANCE {
        return None;
    }
    Some((addr as i64) | TAG_HEAP)
}

/// Borrows `addr` as a generator/coroutine value, or `None` for every other
/// kind.
///
/// Only generators that started and have not finished need finalization, so
/// [`crate::core::fiber::needs_finalization`] filters afterwards.
///
/// # Safety
///
/// `addr` must be a live registered cell address.
unsafe fn fiber_at(addr: usize) -> Option<i64> {
    // SAFETY: the caller guarantees a live registered cell.
    if unsafe { object_at(addr) }.kind != crate::value::KIND_FIBER {
        return None;
    }
    Some((addr as i64) | TAG_HEAP)
}

/// The callable `__del__` a finalizer must invoke, or [`crate::value::NONE`].
///
/// Special methods are resolved on the type and never through the instance
/// dictionary; [`crate::value::class_lookup`] follows the MRO and also sees a
/// function attached after class creation (`C.__del__ = f`). Re-resolving at
/// call time matches CPython's `slot_tp_finalize`, which looks the name up
/// when it runs and silently does nothing if the class no longer has it.
///
/// Read-only class-namespace work: it takes the overlay/deleted locks but
/// allocates nothing, so it can run during a collection from the collecting
/// thread (local mode) or while the world is stopped (shared mode).
fn finalizer_method(instance: i64) -> i64 {
    let Some(class) = crate::value::instance_class_value(instance) else {
        return crate::value::NONE;
    };
    // A sweep asks this for every dead instance, and garbage usually comes from
    // a handful of classes without a finalizer: remember those.
    let epoch = crate::value::class_epoch();
    let slot = (class as usize >> 4) % WITHOUT_FINALIZER_SLOTS;
    if WITHOUT_FINALIZER.with(|known| known[slot].get()) == (class, epoch) {
        return crate::value::NONE;
    }
    let method = finalizer_method_of_class(class);
    if method == crate::value::NONE {
        WITHOUT_FINALIZER.with(|known| known[slot].set((class, epoch)));
    }
    method
}

const WITHOUT_FINALIZER_SLOTS: usize = 64;

thread_local! {
    /// Classes [`finalizer_method`] found without `__del__`, each with the
    /// class epoch that answer belongs to.
    static WITHOUT_FINALIZER: [Cell<(i64, u64)>; WITHOUT_FINALIZER_SLOTS] =
        const { [const { Cell::new((0, 0)) }; WITHOUT_FINALIZER_SLOTS] };
}

fn finalizer_method_of_class(class: i64) -> i64 {
    match crate::value::class_lookup(class, "__del__") {
        Some(crate::value::ClassEntry::Method(_, function)) => function,
        // `C.__del__ = f` installs the slot after class creation.
        Some(crate::value::ClassEntry::Attr(value)) => {
            if crate::value::as_function(value).is_some() {
                value
            } else {
                crate::value::NONE
            }
        }
        _ => crate::value::NONE,
    }
}

/// Calls `function(instance)` with the receiver bound like a dunder method.
///
/// Mirrors the binder used by the `__str__`/`__repr__` dispatch: a generated
/// method carries parameter metadata and needs the full-entry trampoline,
/// while a raw `function_new` value is called positionally. The receiver and
/// the function are reachable through the instance (which the drain pins), so
/// no additional root is needed.
fn call_finalizer(function: i64, instance: i64) -> i64 {
    let argument = [instance];
    if crate::value::function_signature(function).is_empty()
        || crate::value::function_full_entry(function) == 0
    {
        return crate::builtins::call(function, 1, argument.as_ptr());
    }
    crate::builtins::call_kw(function, 1, argument.as_ptr(), 0, std::ptr::null())
}

/// Queues `instance` for `__del__` unless its cell was already claimed.
///
/// Returns `true` when the instance was newly queued. `addr` is the instance's
/// cell address, `shared` whether it belongs to the process-wide heap, and
/// `clear_weak` whether weak references must be cleared before the finalizer
/// runs (cyclic garbage; see [`FinalizerRecord::clear_weak`]).
fn queue_finalizer(addr: usize, instance: i64, shared: bool, clear_weak: bool) -> bool {
    let mut state = lock_finalizers();
    if state.tracked.contains_key(&addr) {
        return false;
    }
    let owner = current_gc_token();
    state.tracked.insert(
        addr,
        FinalizerRecord {
            owner,
            shared,
            ran: false,
            clear_weak,
        },
    );
    TRACKED_FINALIZERS.fetch_add(1, Ordering::Relaxed);
    state.pending.push(PendingFinalizer {
        instance,
        owner,
        shared,
        fiber: false,
    });
    PENDING_FINALIZERS.fetch_add(1, Ordering::AcqRel);
    true
}

/// Queues `value` (an unreachable generator still owing `finally` blocks) for
/// `close()`-style finalization unless its cell is already pending.
///
/// `owner` is the GC token of the thread that last drove the fiber. Unlike a
/// `__del__` receiver, a generator is finalized by resuming its stackful body,
/// which is only valid on the thread that owns the fiber's saved root set, so
/// the item is never shared: [`run_pending_finalizers`] hands it back only on
/// that thread.
fn queue_fiber(addr: usize, value: i64, owner: u64) -> bool {
    let mut state = lock_finalizers();
    // The pin keeps a queued generator off the white list, so a later cycle
    // normally never reaches this point for the same cell; the explicit check
    // makes the exactly-once rule independent of that invariant.
    if state
        .pending
        .iter()
        .any(|item| item.fiber && item.addr() == addr)
    {
        return false;
    }
    state.pending.push(PendingFinalizer {
        instance: value,
        owner,
        shared: false,
        fiber: true,
    });
    PENDING_FINALIZERS.fetch_add(1, Ordering::AcqRel);
    true
}

/// Runs queued `__del__` calls. Returns whether at least one finalizer was
/// taken from the queue.
///
/// Called after a collection and from safepoints/thread exit: every such point
/// holds no GC lock and the caller's live values are described by the roots
/// the collector already knows. The whole drainable batch is moved from the
/// pending queue into the pinned `draining` set under the finalizer lock, so a
/// collection racing this drain (or one nested inside a finalizer) keeps every
/// receiver — and, through it, its `__del__` method and attributes — alive
/// until the drain finishes. The methods run with no lock held. A raising
/// finalizer is reported like CPython's unraisable output and cleared.
///
/// `gc.collect()` uses the return value to run one settling collection when
/// finalizers ran: the receivers of acyclic finalizers were kept alive for the
/// call and their weak references deliberately left armed, so a second pass is
/// needed to clear those references and reclaim the receivers that were *not*
/// resurrected, inside the same `gc.collect()` call.
pub(crate) fn run_pending_finalizers() -> bool {
    if !finalizers_pending() {
        return false;
    }
    // A propagating exception owns the thread's exception state; invoking user
    // code now would clobber it (and the report below would clear it). Defer
    // the drain to a clean safepoint.
    if exc::pending() {
        return false;
    }
    if RUNNING_FINALIZERS.with(Cell::get) {
        // A finalizer allocated and reached a safepoint: the outer drain keeps
        // going once it returns.
        return false;
    }
    RUNNING_FINALIZERS.with(|running| running.set(true));
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            RUNNING_FINALIZERS.with(|running| running.set(false));
        }
    }
    let _guard = ResetGuard;

    let owner = current_gc_token();
    // A private-heap instance must run on its owner thread; a shared one is
    // reachable from the process-wide heap, so any thread may run it. A
    // generator is different: finalizing it resumes its stackful body, which
    // is only valid on the thread that last drove the fiber, so it is always
    // owner-bound even in the shared heap. Taking the whole batch before the
    // first call pins every peer for the rest of the drain (see
    // `FinalizerState::draining`).
    let batch: Vec<PendingFinalizer> = {
        let mut state = lock_finalizers();
        let mut batch = Vec::new();
        // One pass in queue order: runnable entries move to the batch, the
        // rest stay queued in their original order. (Removing them one by one
        // from the middle was quadratic in the queue length.)
        let queued = std::mem::take(&mut state.pending);
        let mut remaining = Vec::with_capacity(queued.len());
        for item in queued {
            let runnable = if item.fiber {
                item.owner == owner
            } else {
                item.shared || item.owner == owner
            };
            if runnable {
                PENDING_FINALIZERS.fetch_sub(1, Ordering::AcqRel);
                batch.push(item);
            } else {
                remaining.push(item);
            }
        }
        state.pending = remaining;
        state
            .draining
            .extend(batch.iter().map(|item| item.instance));
        batch
    };
    if batch.is_empty() {
        return false;
    }
    let _pins = DrainPins(batch.iter().map(|item| item.instance).collect::<Vec<i64>>());
    let closes_fibers = batch.iter().any(|item| item.fiber);
    for item in &batch {
        {
            // The exactly-once record marks the cell as finalized immediately
            // before the call, like CPython's `slot_tp_finalize`.
            let mut state = lock_finalizers();
            if let Some(record) = state.tracked.get_mut(&item.addr()) {
                record.ran = true;
            }
        }
        if item.fiber {
            // `close()` semantics for an unreachable generator: the body may
            // run `finally` blocks and raise, so it happens here, never under
            // a GC lock. `needs_finalization` is false once the close ran, so
            // a later collection treats the (now closed) fiber as ordinary
            // garbage. A raising body is reported by the fiber module itself.
            crate::core::fiber::finalize_unreachable(item.instance);
        } else {
            let function = finalizer_method(item.instance);
            if function != crate::value::NONE {
                call_finalizer(function, item.instance);
            }
            if exc::pending() {
                // A raising finalizer is CPython's `slot_tp_finalize` report:
                // `object` is None and `err_msg` names the deallocator; clear
                // the pending slot afterwards.
                let message = format!(
                    "Exception ignored while calling deallocator {}",
                    crate::value::repr(function)
                );
                exc::report_unraisable(exc::pending_value(), crate::value::NONE, &message);
            }
        }
    }
    if closes_fibers {
        // Closing a generator releases its 1 MiB stack. Rebase the
        // stack-pressure trigger on the storage that is actually still live,
        // so the next collection does not wait for another window on top of
        // stacks this drain already freed.
        rebase_external_trigger();
    }
    true
}

/// Rebases the external-memory trigger on what is currently held.
fn rebase_external_trigger() {
    let live = super::external::bytes();
    if shared() {
        let mut heap = lock_global();
        heap.last_collection_external_bytes = live;
        heap.refresh_external_limit();
    } else {
        HEAP.with(|cell| {
            let mut heap = cell.borrow_mut();
            heap.last_collection_external_bytes = live;
            heap.refresh_external_limit();
        });
    }
}

/// Addresses of every finalizer record of any thread or heap.
///
/// Snapshotting the already-claimed cells before the candidate scan lets the
/// resurrection pass skip an object whose finalizer ran (or is queued) in an
/// earlier cycle without re-classifying it. Those cells are left white and are
/// swept normally.
fn tracked_finalizer_addresses() -> AddressKeys {
    if TRACKED_FINALIZERS.load(Ordering::Relaxed) == 0 {
        return AddressKeys::default();
    }
    lock_finalizers().tracked.keys().copied().collect()
}

/// Targets whose weak references must be cleared *before* the finalizer runs.
///
/// Only cyclic finalizer candidates appear here: CPython clears weak
/// references to cyclic garbage during collection. An acyclic candidate keeps
/// its references armed until the settling collection (see
/// [`FinalizerRecord::clear_weak`]).
fn forced_weak_clear_targets() -> AddressKeys {
    if TRACKED_FINALIZERS.load(Ordering::Relaxed) == 0 {
        return AddressKeys::default();
    }
    let state = lock_finalizers();
    state
        .tracked
        .iter()
        .filter(|(_, record)| !record.ran && record.clear_weak)
        .map(|(&addr, _)| addr)
        .collect()
}

/// Pushes the raw addresses of `addr`'s direct children that are registered
/// and still white in the current cycle.
///
/// Mirrors the edge set of [`trace`] for the shapes a finalizable object's
/// cycle is built from: lists, tuples, sets, dicts, namespaces, instances
/// (class plus attributes), classes (MRO namespaces), default dicts, dict
/// views, memory views, supers, templates and iterators. Native payload kinds
/// that own no common Python-level cycle (queues, fibers, files, exceptions,
/// closures, ...) are not followed.
///
/// Under-detecting a cycle is safe: the receiver is then treated as acyclic
/// and its weak references stay armed until the settling collection, instead
/// of being cleared eagerly. The classification only decides *when* a weak
/// reference is cleared, never whether an object is reclaimed.
///
/// # Safety
///
/// The caller must run on a stopped world (the local collector, or the shared
/// final rescan), so payload readers cannot race a mutator.
unsafe fn push_white_children(addr: usize, addresses: &AddressSet, out: &mut Vec<usize>) {
    let mut push = |value: i64| {
        if value & TAG_MASK != TAG_HEAP {
            return;
        }
        let child = (value & !TAG_MASK) as usize;
        if child == 0 || !addresses.contains(&child) {
            return;
        }
        // SAFETY: a registered cell stays live until the sweep releases it.
        if unsafe { object_at(child) }.marked.load(Ordering::Acquire) != WHITE {
            return;
        }
        out.push(child);
    };
    let tagged = (addr as i64) | TAG_HEAP;
    if let Some(items) = crate::value::as_list(tagged) {
        for &item in items {
            push(item);
        }
        return;
    }
    if let Some(items) = crate::value::as_tuple(tagged) {
        for &item in items {
            push(item);
        }
        return;
    }
    if let Some(items) = crate::value::as_set(tagged) {
        for &item in items {
            push(item);
        }
        return;
    }
    if let Some(pairs) = crate::value::as_dict(tagged) {
        for &(key, value) in pairs {
            push(key);
            push(value);
        }
        return;
    }
    if let Some(pairs) = crate::value::as_namespace(tagged) {
        for (_, value) in pairs {
            push(*value);
        }
        return;
    }
    if let Some(class) = crate::value::instance_class_value(tagged) {
        push(class);
        if let Some(attrs) = crate::value::instance_attributes(tagged) {
            if let Some(mapping) = attrs.live_dict() {
                push(mapping);
            }
            attrs.trace_values(&mut push);
        }
        return;
    }
    if crate::value::as_class(tagged).is_some() {
        for ancestor in crate::value::class_mro(tagged) {
            for (_, value) in crate::value::class_namespace(ancestor) {
                push(value);
            }
        }
        return;
    }
    // SAFETY: `addr` names a live registered cell; stop-the-world contract.
    let obj = unsafe { object_at(addr) };
    match obj.data_ref() {
        ObjDataRef::Cell(value) => push(value),
        ObjDataRef::Iter(state) => push(state.target),
        ObjDataRef::DefaultDict(state) => {
            push(state.factory);
            for (key, value) in state.pairs.live_entries() {
                push(key);
                push(value);
            }
        }
        ObjDataRef::Deque(state) => {
            for &item in state.live_items() {
                push(item);
            }
        }
        ObjDataRef::LruCache(state) => {
            push(state.cache);
            push(state.wrapped);
            for node in &state.nodes {
                push(node.key);
                push(node.value);
            }
        }
        ObjDataRef::DictView(state) => push(state.dict),
        ObjDataRef::MemoryView(state) => {
            push(state.buffer);
            if state.owner != crate::value::NONE {
                push(state.owner);
            }
            if state.owned_view != crate::value::NONE {
                push(state.owned_view);
            }
        }
        ObjDataRef::Super(state) => {
            push(state.class);
            push(state.object);
        }
        ObjDataRef::Template(state) => {
            for &string in &state.strings {
                push(string);
            }
            for &interpolation in &state.interpolations {
                push(interpolation);
            }
        }
        ObjDataRef::Interpolation(state) => {
            push(state.value);
            push(state.format_spec);
        }
        ObjDataRef::MemIo(_) => {}
        ObjDataRef::Complex(_) => {}
        _ => {}
    }
}

/// Upper bound on the white cells one candidate classification may visit.
///
/// A graph larger than this is reported as cyclic: eager weak-reference
/// clearing is the previous, safe behaviour and keeps a pathological white
/// subgraph from turning every finalizer into an unbounded walk.
const WHITE_CYCLE_VISIT_LIMIT: usize = 1 << 17;

/// Whether `start` is reachable from itself through white objects.
///
/// A finalizable white instance that lies on a cycle is cyclic garbage: its
/// weak references are cleared before the finalizer runs. An instance in an
/// acyclic unreachable tree is treated like a reference-counted deallocation:
/// the weak references stay armed during finalization.
///
/// The walk covers the same white subgraph as [`push_white_children`]; a
/// traversal that grows beyond [`WHITE_CYCLE_VISIT_LIMIT`] cells reports a
/// cycle (the previous eager-clear behaviour) instead of scanning unbounded.
///
/// # Safety
///
/// Same stopped-world contract as [`push_white_children`].
unsafe fn is_white_cycle(start: usize, addresses: &AddressSet) -> bool {
    let mut visited = AddressKeys::<usize>::default();
    let mut stack: Vec<usize> = Vec::new();
    let mut children: Vec<usize> = Vec::new();
    // SAFETY: the caller guarantees a stopped world.
    push_white_children(start, addresses, &mut children);
    for &child in &children {
        if child == start {
            return true;
        }
        stack.push(child);
    }
    let mut visits = 0usize;
    while let Some(node) = stack.pop() {
        if !visited.insert(node) {
            continue;
        }
        visits += 1;
        if visits > WHITE_CYCLE_VISIT_LIMIT {
            return true;
        }
        children.clear();
        // SAFETY: as above; `node` is a registered white cell.
        push_white_children(node, addresses, &mut children);
        for &child in &children {
            if child == start {
                return true;
            }
            if !visited.contains(&child) {
                stack.push(child);
            }
        }
    }
    false
}

/// Resurrects unreachable instances of the thread-local heap whose class
/// defines `__del__` and unreachable generators whose body still owes its
/// `finally` blocks a run, and queues their finalizer, before the sweep
/// releases cells.
///
/// Runs with the only thread stopped and after the final worklist drain, so
/// white means unreachable. Each queued object is marked grey: the sweep
/// keeps it and the following drain traces its attributes/frame, which the
/// finalizer reads later. An instance already tracked (its finalizer ran in
/// an earlier cycle) is left white and reclaimed normally; a generator whose
/// close already ran no longer needs finalization and is reclaimed the same
/// way.
///
/// The white subgraph is inspected first, while every candidate is still
/// white, to classify cyclic garbage (whose weak references must be cleared
/// before the finalizer) against an acyclic receiver (whose weak references
/// stay armed until it has been finalized).
fn resurrect_local_finalizers(heap: &HeapState) {
    let tracked = tracked_finalizer_addresses();
    let mut candidates: Vec<(usize, i64, bool)> = Vec::new();
    let mut fibers: Vec<(usize, i64, u64)> = Vec::new();
    for &obj in &heap.objects {
        // SAFETY: every registered pointer is live and the sweep has not
        // released a cell yet.
        if unsafe { (*obj).marked.load(Ordering::Acquire) } != WHITE {
            continue;
        }
        let addr = obj as usize;
        if tracked.contains(&addr) {
            continue;
        }
        // SAFETY: as above; the payload (if any) is intact.
        if let Some(instance) = unsafe { instance_at(addr) } {
            let method = finalizer_method(instance);
            if method == crate::value::NONE
                || crate::modules::asyncio::task::finalizer_is_idle(method, instance)
            {
                continue;
            }
            // SAFETY: the only thread is stopped, so the white graph is stable.
            let cyclic = unsafe { is_white_cycle(addr, &heap.addresses) };
            candidates.push((addr, instance, cyclic));
        } else if let Some(fiber) = unsafe { fiber_at(addr) } {
            if crate::core::fiber::needs_finalization(fiber) {
                let owner = crate::value::as_fiber(fiber)
                    .map(crate::core::fiber::FiberState::drive_token)
                    .unwrap_or_else(current_gc_token);
                fibers.push((addr, fiber, owner));
            }
        }
    }
    for (addr, instance, cyclic) in candidates {
        if queue_finalizer(addr, instance, false, cyclic) {
            mark_grey(addr);
        }
    }
    for (addr, fiber, owner) in fibers {
        if queue_fiber(addr, fiber, owner) {
            mark_grey(addr);
        }
    }
}

/// Resurrects unreachable instances of the process-wide heap whose class
/// defines `__del__` and unreachable generators that still need closing.
///
/// Runs in the final stop-the-world phase, after the rescan and before the
/// weak table freeze: no cell is released until the partition, so the
/// candidate addresses stay valid while the class namespaces are inspected
/// without holding the heap lock. `addresses` is the rescan's registry index;
/// it restricts the structural weak-reference classification to this heap.
/// `live_tokens` is the set of GC tokens of threads that are still registered;
/// a generator whose driving thread has exited is abandoned instead of being
/// queued (see [`crate::core::fiber::FiberState::abandon_without_finalizing`]).
fn resurrect_shared_finalizers(addresses: &AddressSet, live_tokens: &HashSet<u64>) {
    // Snapshot the white cells under the heap lock; the class lookups below
    // take class-namespace locks and must not run under it.
    let candidates: Vec<usize> = {
        let heap = lock_global();
        let mut candidates = Vec::new();
        for &obj in &heap.objects {
            // SAFETY: every registered pointer is live and the sweep has not
            // released a cell yet.
            if unsafe { (*obj).marked.load(Ordering::Acquire) } == WHITE {
                candidates.push(obj as usize);
            }
        }
        candidates
    };
    let tracked = tracked_finalizer_addresses();
    let mut queued: Vec<(usize, i64, bool)> = Vec::new();
    let mut fibers: Vec<(usize, i64, u64)> = Vec::new();
    for addr in candidates {
        if tracked.contains(&addr) {
            continue;
        }
        // SAFETY: the world is stopped and no cell has been released, so the
        // address still names a live registered object.
        if let Some(instance) = unsafe { instance_at(addr) } {
            let method = finalizer_method(instance);
            if method == crate::value::NONE
                || crate::modules::asyncio::task::finalizer_is_idle(method, instance)
            {
                continue;
            }
            // SAFETY: every other thread is parked at a safepoint, so the white
            // graph cannot change under the walk.
            let cyclic = unsafe { is_white_cycle(addr, addresses) };
            queued.push((addr, instance, cyclic));
        } else if let Some(fiber) = unsafe { fiber_at(addr) } {
            if crate::core::fiber::needs_finalization(fiber) {
                let owner = crate::value::as_fiber(fiber)
                    .map(crate::core::fiber::FiberState::drive_token)
                    .unwrap_or_else(current_gc_token);
                if live_tokens.contains(&owner) {
                    fibers.push((addr, fiber, owner));
                } else if let Some(ptr) = crate::value::fiber_raw(fiber) {
                    // SAFETY: the white fiber is unreachable, the world is
                    // stopped and no cell is released, so this is the only
                    // owner of the payload.
                    unsafe { (*ptr).abandon_without_finalizing() };
                }
            }
        }
    }
    for (addr, instance, cyclic) in queued {
        if queue_finalizer(addr, instance, true, cyclic) {
            mark_grey(addr);
        }
    }
    for (addr, fiber, owner) in fibers {
        if queue_fiber(addr, fiber, owner) {
            mark_grey(addr);
        }
    }
}

/// Marks queued and in-flight finalizer receivers as roots.
///
/// A queued instance is not reachable from the program any more (that is why
/// it was queued), but its finalizer still has to run on the intact object,
/// including everything `__del__` may read. `addresses` restricts the mark to
/// the heap being collected, so a private test heap never marks a cell of
/// another heap.
fn mark_finalizer_pins(addresses: &AddressSet) {
    let state = lock_finalizers();
    for item in &state.pending {
        if addresses.contains(&item.addr()) {
            mark_grey(item.addr());
        }
    }
    for &instance in &state.draining {
        let addr = (instance & !TAG_MASK) as usize;
        if addresses.contains(&addr) {
            mark_grey(addr);
        }
    }
}

/// Drops tracked records of this thread's private heap whose cell the sweep
/// released.
///
/// A record must not outlive the cell: the pool may hand the same address to
/// a new object, which must be finalizable again. Records of other threads,
/// of the shared heap and of surviving cells are left alone.
fn forget_finalized_local(addresses: &AddressSet) {
    if TRACKED_FINALIZERS.load(Ordering::Relaxed) == 0 {
        return;
    }
    let owner = current_gc_token();
    let mut state = lock_finalizers();
    let before = state.tracked.len();
    state.tracked.retain(|&addr, record| {
        record.shared || record.owner != owner || addresses.contains(&addr)
    });
    let removed = before - state.tracked.len();
    if removed > 0 {
        TRACKED_FINALIZERS.fetch_sub(removed, Ordering::Relaxed);
    }
}

/// Drops tracked records of the shared heap whose cells the sweep is about to
/// return to the pool.
///
/// Runs under the heap lock, immediately before [`ObjectPool::reclaim`];
/// [`FinalizerState`] is a leaf lock, so this cannot deadlock with the
/// partition that already finished.
fn forget_finalized_shared(whites: &[*mut HydroObj]) {
    if TRACKED_FINALIZERS.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut state = lock_finalizers();
    let mut removed = 0;
    for &obj in whites {
        let addr = obj as usize;
        if state.tracked.get(&addr).is_some_and(|record| record.shared) {
            state.tracked.remove(&addr);
            removed += 1;
        }
    }
    if removed > 0 {
        TRACKED_FINALIZERS.fetch_sub(removed, Ordering::Relaxed);
    }
}

/// Re-tags the calling thread's finalizer records after its private heap was
/// migrated into the shared heap.
///
/// The cells are now part of the process-wide registry, so their records must
/// be forgotten by the shared sweep (a private sweep no longer runs) and their
/// queued `__del__` finalizers may run on any thread. Generator finalizers stay
/// owner-bound: resuming a fiber is only valid on the thread that owns its
/// saved context.
fn finalizers_enable_shared() {
    if TRACKED_FINALIZERS.load(Ordering::Relaxed) == 0
        && PENDING_FINALIZERS.load(Ordering::Relaxed) == 0
    {
        return;
    }
    let token = current_gc_token();
    let addresses = lock_global().addresses.clone();
    let mut state = lock_finalizers();
    for item in &mut state.pending {
        // A generator finalizer stays bound to the thread that owns the
        // fiber's saved context even after its heap becomes shared.
        if item.fiber {
            continue;
        }
        if item.owner == token && addresses.contains(&item.addr()) {
            item.shared = true;
        }
    }
    for record in state.tracked.values_mut() {
        if record.owner == token {
            record.shared = true;
        }
    }
}

/// Drops the finalizer bookkeeping of an exited thread's private heap.
///
/// Its queued methods can never run now (the owning heap is gone), so they are
/// discarded; records of the shared heap (migrated earlier) stay, because
/// those objects live on. Removing the records keeps a later allocation at
/// the same address finalizable.
fn finalizers_forget_thread(token: u64) {
    let mut state = lock_finalizers();
    let before_pending = state.pending.len();
    // A shared instance finalizer stays runnable by another thread. A
    // generator finalizer cannot: its fiber must be resumed by the thread
    // whose saved context it carries, so the entry dies with that thread.
    state
        .pending
        .retain(|item| item.owner != token || (item.shared && !item.fiber));
    let removed_pending = before_pending - state.pending.len();
    if removed_pending > 0 {
        PENDING_FINALIZERS.fetch_sub(removed_pending, Ordering::AcqRel);
    }
    let before = state.tracked.len();
    state
        .tracked
        .retain(|_, record| record.owner != token || record.shared);
    let removed = before - state.tracked.len();
    if removed > 0 {
        TRACKED_FINALIZERS.fetch_sub(removed, Ordering::Relaxed);
    }
}

/// Drops the whole finalizer bookkeeping (runtime reset).
fn finalizers_reset() {
    let mut state = lock_finalizers();
    state.pending.clear();
    state.draining.clear();
    state.tracked.clear();
    PENDING_FINALIZERS.store(0, Ordering::Release);
    TRACKED_FINALIZERS.store(0, Ordering::Release);
    // Do not clear `RUNNING_FINALIZERS`: a reset during a finalizer must not
    // let a nested drain start.
}

/// Clears weak references whose targets are white and drops entries whose
/// reference object is white, before a local sweep releases any cell.
///
/// Only entries of this thread's private heap are touched: a parallel test
/// thread owns a different address set, so its entries must be left alone.
/// References whose target died with an armed callback are returned so the
/// caller can resurrect them (mark them grey) before the sweep; the callback
/// itself is pinned and queued in the weak table.
fn clear_weakrefs_local(heap: &HeapState) -> Vec<usize> {
    // Cyclic finalizer candidates were resurrected (grey) together with every
    // other queued receiver, but CPython clears weak references to cyclic
    // garbage before its finalizers run. The forced set holds exactly those
    // candidates; an acyclic receiver's references must stay armed until its
    // finalizer has run, so the plain white check deliberately leaves them
    // alone (the receiver is grey here).
    let forced = forced_weak_clear_targets();
    let mut weak = lock_weak();
    let mut actions: Vec<(usize, i64)> = Vec::new();
    weak.refs.retain(|&ref_addr, entry| {
        if entry.shared || !heap.addresses.contains(&ref_addr) {
            return true;
        }
        // SAFETY: the address came from this heap's registry and the sweep has
        // not released it yet.
        let ref_live = unsafe { object_at(ref_addr).marked.load(Ordering::Acquire) != WHITE };
        // A target is dead when it is white in this cycle *or* no longer
        // registered at all: an entry that outlived its target's cell (for
        // example one whose clear pass was skipped) must not keep a dangling
        // address that a later resolve would mark or hand out. A cyclic
        // finalizer candidate is forced dead even though this collection keeps
        // its cell alive for the finalizer.
        let target_dead = entry.target != 0
            && (forced.contains(&entry.target)
                || !heap.addresses.contains(&entry.target)
                // SAFETY: as above; a registered white target is still a live
                // cell here.
                || unsafe { object_at(entry.target).marked.load(Ordering::Acquire) == WHITE });
        if target_dead {
            entry.target = 0;
            let callback = take_callback(entry);
            if callback != crate::value::NONE {
                actions.push((ref_addr, callback));
                // The callback receives the reference and may ask for its
                // cached hash; the next collection drops the entry.
                return true;
            }
        }
        ref_live
    });
    let mut resurrect = Vec::with_capacity(actions.len());
    for (ref_addr, callback) in actions {
        queue_weakref_callback(&mut weak, ref_addr, callback);
        resurrect.push(ref_addr);
    }
    resurrect
}

/// Freezes the shared weak table at the end of the final rescan.
///
/// Runs with every other thread parked, before the sweep releases the white
/// cells. References whose object did not survive are removed; targets that
/// did not survive are cleared. Armed callbacks are queued and their reference
/// objects are marked grey (and pinned) so they survive the sweep until the
/// callback runs; the marking is drained after releasing the weak/heap locks.
/// From here until the end of the cycle every recorded target is live, so
/// `weakref.__call__` can return it without a registry lookup.
fn clear_weakrefs_shared() {
    // Cyclic finalizer candidates are already grey (resurrected above) but
    // their weak references must be cleared in this cycle; acyclic receivers
    // keep theirs until the settling collection after their finalizer runs.
    let forced = forced_weak_clear_targets();
    let mut resurrect: Vec<usize> = Vec::new();
    {
        let mut weak = lock_weak();
        let heap = lock_global();
        let mut actions: Vec<(usize, i64)> = Vec::new();
        weak.refs.retain(|&ref_addr, entry| {
            if !entry.shared {
                return true;
            }
            let ref_live = shared_object_live_locked(&heap, ref_addr);
            let target_dead = entry.target != 0
                && (forced.contains(&entry.target)
                    || !shared_object_live_locked(&heap, entry.target));
            if target_dead {
                entry.target = 0;
                let callback = take_callback(entry);
                if callback != crate::value::NONE {
                    actions.push((ref_addr, callback));
                    // See `clear_weakrefs_local`.
                    return true;
                }
            }
            ref_live
        });
        for (ref_addr, callback) in actions {
            queue_weakref_callback(&mut weak, ref_addr, callback);
            resurrect.push(ref_addr);
        }
        WEAK_FROZEN.store(true, Ordering::SeqCst);
    }
    // The world is stopped, so no mutator can observe the pins or the queue
    // yet. Trace the resurrected references (and, through them, the callback
    // edges) without holding the weak or heap lock.
    for addr in resurrect {
        mark_grey(addr);
    }
    drain_worklist();
}

/// Liveness test for a caller already holding the heap lock.
fn shared_object_live_locked(heap: &HeapState, addr: usize) -> bool {
    if addr == 0 || !heap.addresses.contains(&addr) {
        return false;
    }
    // SAFETY: registered objects are live until the sweep releases them; the
    // caller holds the heap lock.
    unsafe { object_at(addr).marked.load(Ordering::Acquire) != WHITE }
}

/// Adopts the calling thread's weak references into the shared heap after
/// [`enable_shared`]. Entries of other (test) heaps that were never migrated
/// stay on their private address set.
fn weakrefs_enable_shared() {
    let mut weak = lock_weak();
    let addresses = lock_global().addresses.clone();
    for (&ref_addr, entry) in weak.refs.iter_mut() {
        if addresses.contains(&ref_addr) {
            entry.shared = true;
        }
    }
}

/// Drops the whole weak table (runtime reset). Process-wide by design: reset
/// is documented as valid only while no runtime thread is alive.
fn weakrefs_reset() {
    let mut weak = lock_weak();
    weak.refs.clear();
    weak.pins.clear();
    weak.pending.clear();
    PENDING_WEAK_CALLBACKS.store(0, Ordering::Release);
    WEAK_CALLBACKS_EXIST.store(false, Ordering::Release);
    WEAK_FROZEN.store(false, Ordering::SeqCst);
    WEAK_PARTITIONED.store(false, Ordering::SeqCst);
}

/// Test-only: forget every weak entry, pin and queued callback.
#[cfg(test)]
pub(crate) fn weakref_tests_clear() {
    let mut weak = lock_weak();
    weak.refs.clear();
    weak.pins.clear();
    weak.pending.clear();
    PENDING_WEAK_CALLBACKS.store(0, Ordering::Release);
    // `WEAK_CALLBACKS_EXIST` is deliberately left set: clearing it could
    // disable callback tracing for a concurrent non-weak test.
    WEAK_FROZEN.store(false, Ordering::SeqCst);
    WEAK_PARTITIONED.store(false, Ordering::SeqCst);
}

/// Test-only: mark a registered reference as cleared without running a
/// collection.
#[cfg(test)]
#[allow(dead_code)] // Used by the module's own test suite when it is declared.
pub(crate) fn weakref_test_kill(reference: i64) {
    let addr = (reference & !crate::value::TAG_MASK) as usize;
    let mut weak = lock_weak();
    let callback = {
        let Some(entry) = weak.refs.get_mut(&addr) else {
            return;
        };
        if entry.target == 0 {
            return;
        }
        entry.target = 0;
        take_callback(entry)
    };
    if callback != crate::value::NONE {
        queue_weakref_callback(&mut weak, addr, callback);
    }
}

/// Serialises unit tests that touch the process-wide weak table.
#[cfg(test)]
pub(crate) static WEAK_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Serialises unit tests around [`reset`].
///
/// A reset frees every registered object, so it must never overlap a test that
/// still uses tagged values from this heap: the other test would observe freed
/// objects (stale class values, corrupted counters). Every resetting test holds
/// the lock across its reset (or across its whole body when it must not be
/// interrupted, as in the stdlib surface test), so resets never interleave with
/// a test that owns the heap.
#[cfg(test)]
pub(crate) static HEAP_RESET_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Acquires [`HEAP_RESET_TEST_LOCK`], ignoring poisoning: a panicking test must
/// not lock the remaining tests out of the heap they reset.
#[cfg(test)]
pub(crate) fn heap_reset_test_guard() -> MutexGuard<'static, ()> {
    HEAP_RESET_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Drains the worklist to a fixed point.
///
/// Each iteration pops one address without holding any lock and traces it
/// (taking the object's graph/queue lock for the duration of that step).
fn drain_worklist() {
    while let Some(addr) = pop_work() {
        // SAFETY: only live registered objects are ever queued.
        unsafe { trace(addr) };
    }
}

// Thread registry and stop-the-world coordination

/// Number of machine words captured per parked thread.
///
/// x86_64 has 16 general-purpose registers. AArch64 has 31 plus `sp`; the
/// 16 most relevant (callee-saved `x19..x29`, `x29`, `x30`, `sp` and the
/// argument/return registers `x0..x2`) are captured, while caller-saved
/// temporaries that are live across the safepoint call are spilled by the
/// caller onto the stack and covered by the stack scan.
const REG_WORDS: usize = 16;

/// Registration and parking state of one runtime thread.
///
/// # Invariants
///
/// * `stack_low`/`stack_high` bound the thread's native stack. They are `0`
///   only until a spawned thread has installed its bounds; the collector
///   refuses to run while a registered thread has unknown bounds.
/// * `saved_sp`/`saved_regs` are written before `parked` is set (release) and
///   describe the thread's live context while it is parked.
/// * `parked` is only changed under the registry mutex, so a collector that
///   observes it set under the same lock sees the saved context.
/// * `exited` means the thread no longer runs user code and is about to be
///   removed from the registry; it is never scanned afterwards.
/// * `pending` mirrors the thread's pending tagged exception so the collector
///   can mark exception objects owned by parked threads.
/// * `handled` mirrors the thread's active exception-handler stack so
///   exceptions reachable only through implicit chaining stay alive.
/// * `roots` holds *scoped* tagged values pushed by [`root_values`] and
///   dropped by [`release_roots`]. The marker returned by `root_values` is an
///   index into this vector, so entries are only ever truncated LIFO and never
///   hold a permanent root.
/// * `permanent_roots` holds tagged values that are only reachable from
///   Rust-side state which outlives the current call (e.g. the arguments of
///   `_thread.start_new_thread` and the classes cached by `type()`). It is
///   append-only for the lifetime of the registration, de-duplicated, cleared
///   only by thread exit or [`reset`], and therefore can never be reached by a
///   [`release_roots`] marker created before or after the root was added.
pub(crate) struct ThreadGc {
    id: i64,
    /// Unique OS-thread token used to associate suspended fiber root ranges.
    token: u64,
    stack_low: AtomicUsize,
    stack_high: AtomicUsize,
    /// Native caller range registered by the outermost fiber resume, plus
    /// the resumed fiber's `caller_ctx` range; scanned as additional roots
    /// while the fiber runs.
    aux_low: AtomicUsize,
    aux_high: AtomicUsize,
    aux2_low: AtomicUsize,
    aux2_high: AtomicUsize,
    parked: AtomicBool,
    exited: AtomicBool,
    saved_sp: AtomicUsize,
    saved_regs: Mutex<[usize; REG_WORDS]>,
    pending: AtomicI64,
    handled: Mutex<Vec<i64>>,
    /// Scoped roots (`root_values`): truncated LIFO by `release_roots`.
    roots: Mutex<Vec<i64>>,
    /// Permanent out-of-stack roots (`add_thread_root`): append-only for the
    /// registration's lifetime and de-duplicated, so no `release_roots` marker
    /// can remove them.
    permanent_roots: Mutex<Vec<i64>>,
    /// Persistent roots (`add_persistent_root`): tagged values that stay
    /// reachable for the lifetime of the registration or until the explicit
    /// slot is removed. Async loop roots and similar long-lived Rust-side
    /// owners use them. Cleared by [`leave_thread`] and [`reset`].
    persistent: Mutex<Vec<i64>>,
}

/// Process-wide registration table, keyed by Python-visible thread id.
static THREAD_GC: LazyLock<Mutex<HashMap<i64, Arc<ThreadGc>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Signalled whenever a thread parks/unparks, registers or exits, and when a
/// collection starts or ends.
static GC_CONDVAR: WaitSignal = WaitSignal::new();

/// Set while a collection is stopping the world. Checked by the safepoint
/// fast path (acquire) and by every waiting loop.
static GC_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Number of currently parked (non-exited) threads, including blocked ones.
static PARKED: AtomicUsize = AtomicUsize::new(0);

/// Serialises collectors; taken with `try_lock` so a second collector skips.
static GC_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Thread-local fast-path scoped roots, enabled once the thread registers with
/// the collector (see [`register_current_thread`]).
struct ScopedRoots {
    active: bool,
    /// Without a destructor the whole record is plain TLS storage that every
    /// call reads directly; unregistering the thread frees the buffer.
    roots: std::mem::ManuallyDrop<Vec<i64>>,
    /// Innermost Python function body currently executing on this thread
    /// (see [`push_call_scope`]), or `NONE` when none. The RAII call-scope
    /// guard saves the previous value, so nesting is restored without a
    /// separate stack vector.
    scope: i64,
}

/// Size of the per-thread ring of recently created native objects.
const RECENT_ROOTS: usize = 256;
const _: () = assert!(
    RECENT_ROOTS.is_power_of_two(),
    "recent-root ring wraps with a mask"
);

/// Batch size used when parking freshly allocated values in the scoped roots.
/// It must not exceed [`RECENT_ROOTS`] so every value in an unflushed batch is
/// still remembered by [`note_recent`].
pub(crate) const SCOPED_ROOT_BATCH: usize = 32;
const _: () = assert!(
    SCOPED_ROOT_BATCH <= RECENT_ROOTS,
    "scoped-root batch must fit in the recent-object ring"
);

thread_local! {
    /// Registration of the calling thread; `None` outside the runtime (and in
    /// local-heap mode before `hydro_runtime_init` registered the main thread).
    static GC_SELF: RefCell<Option<Arc<ThreadGc>>> = const { RefCell::new(None) };
    /// Scoped out-of-stack roots (`root_values`/`push_scoped_root`). They live
    /// in a thread-local vector on the mutator fast path (no `Arc` clone, no
    /// mutex); [`publish_scoped_roots`] mirrors them into the thread's
    /// registration before the thread parks, where the stop-the-world
    /// collector reads them.
    static SCOPED_ROOTS: UnsafeCell<ScopedRoots> = const {
        UnsafeCell::new(ScopedRoots {
            active: false,
            roots: std::mem::ManuallyDrop::new(Vec::new()),
            scope: crate::value::NONE,
        })
    };
    /// Ring of the most recently created native objects ([`note_recent`]).
    /// Stored complemented (`!value`) because thread-local storage of a
    /// spawned thread sits inside the stack range the conservative scan
    /// walks, and a plain pointer here would pin every recent object for
    /// *every* collection, explicit ones included. Kept separate from
    /// `SCOPED_ROOTS` so the allocation hot path updates `Cell`s without a
    /// `RefCell` borrow flag.
    static RECENT_ROOTS_RING: ([Cell<i64>; RECENT_ROOTS], Cell<usize>) = const {
        (
            [const { Cell::new(!1) }; RECENT_ROOTS],
            const { Cell::new(0) },
        )
    };
    /// Additional root ranges of the outermost fiber resume on this thread:
    /// the live native caller frames and the resumed fiber's `caller_ctx`. A
    /// `(0, 0)` entry is unused. Kept as two plain cells so the generator
    /// fast path writes/clears only its native caller range.
    static AUX_MAIN: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    static AUX_CTX: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// One conservative root range of a live fiber object.
///
/// A fiber registers its private stack and its two register contexts once, at
/// creation, and removes them in `Drop`. The collector scans an entry only
/// while [`crate::fiber::range_is_live`] reports the corresponding part as
/// live: a stale register frame from an earlier switch must not retain values
/// (it typically holds the fiber's own handle, which would make every
/// abandoned generator immortal).
#[derive(Clone, Copy)]
struct FiberRootRange {
    /// Address of the fiber payload that owns the range.
    fiber: usize,
    /// Which part of the fiber the range covers.
    kind: crate::fiber::FiberRootKind,
    /// First byte of the range.
    low: usize,
    /// One past the last byte.
    high: usize,
}

/// Per-fiber root ranges, indexed by [`fiber_root_slot`].
///
/// A fiber registers exactly its stack, its own saved registers and its
/// caller's saved registers, so three fixed slots per fiber give O(1)
/// insertion and removal by fiber address without scanning the live fiber
/// set. Traversal visits the same ranges as a flat list would.
type FiberRootSlots = [Option<FiberRootRange>; 3];

/// Registry of fiber root ranges, keyed by owning fiber payload address.
///
/// Hashing the runtime-owned aligned slot addresses with the collector's own
/// mixer keeps insertion and removal O(1) without `RandomState` overhead.
type FiberRootMap = HashMap<usize, FiberRootSlots, BuildHasherDefault<AddressHasher>>;

/// Position of `kind` in a [`FiberRootSlots`] array.
fn fiber_root_slot(kind: crate::fiber::FiberRootKind) -> usize {
    match kind {
        crate::fiber::FiberRootKind::Stack => 0,
        crate::fiber::FiberRootKind::Registers => 1,
        crate::fiber::FiberRootKind::CallerRegisters => 2,
    }
}

/// Conservative root ranges of live fiber objects.
///
/// Registrations live outside the `ThreadGc` record because a fiber object may
/// be collected by another thread. Scanning is driven by each fiber's current
/// state (see [`FiberRootRange`]), not by the thread that created it, so a
/// suspended fiber's frame values stay reachable even if its creator exited,
/// and a fiber resumed by another thread is never scanned while it runs.
/// Payloads are unregistered in `Drop` under the registry lock, before the
/// storage they describe is freed.
static FIBER_ROOT_RANGES: LazyLock<Mutex<FiberRootMap>> =
    LazyLock::new(|| Mutex::new(FiberRootMap::default()));

/// Source of the per-thread tokens that own suspended fiber root ranges.
///
/// Unlike [`current_thread_id`] (a Python-visible identity that every
/// never-spawned thread claims as `1`, which makes parallel unit tests
/// indistinguishable), a token is unique for the lifetime of the OS thread.
static NEXT_GC_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static GC_TOKEN: Cell<u64> = const { Cell::new(0) };
}

#[inline(always)]
pub(crate) fn current_gc_token() -> u64 {
    GC_TOKEN.with(|token| {
        let value = token.get();
        if value != 0 {
            return value;
        }
        init_gc_token(token)
    })
}

#[cold]
#[inline(never)]
fn init_gc_token(token: &Cell<u64>) -> u64 {
    let value = NEXT_GC_TOKEN.fetch_add(1, Ordering::Relaxed);
    token.set(value);
    value
}

fn lock_fiber_ranges() -> MutexGuard<'static, FiberRootMap> {
    FIBER_ROOT_RANGES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Locks the thread registry, ignoring poisoning: a panic in user code must
/// not prevent other threads from parking or registering.
fn lock_thread_registry() -> MutexGuard<'static, HashMap<i64, Arc<ThreadGc>>> {
    THREAD_GC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Returns the calling thread's registration, if any.
fn current_gc() -> Option<Arc<ThreadGc>> {
    GC_SELF.with(|cell| cell.borrow().clone())
}

/// Runs `f` with this thread's scoped-root state.
///
/// # Safety
///
/// The scoped-root set belongs to the owning thread and every access goes
/// through this helper, one at a time (mutator LIFO discipline; the collector
/// reads published copies or a parked snapshot, never this cell while the
/// mutator runs). No closure passed here re-enters `with_scoped_roots`.
#[inline]
fn with_scoped_roots<R>(f: impl FnOnce(&mut ScopedRoots) -> R) -> R {
    SCOPED_ROOTS.with(|state| {
        // SAFETY: see the helper contract; the cell is owned by this thread
        // and access is strictly sequential.
        f(unsafe { &mut *state.get() })
    })
}

/// Mirrors the calling thread's fast-path scoped roots into its registration
/// so a collector on another thread sees them while this thread is parked.
fn publish_scoped_roots(gc: &ThreadGc) {
    with_scoped_roots(|state| {
        let mut published = gc
            .roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        published.clear();
        if state.active {
            published.extend_from_slice(&state.roots);
            extend_recent_roots(&mut published);
        }
    });
}

/// Captures all registers the collector needs for the calling thread.
fn capture_registers() -> [usize; REG_WORDS] {
    let dumped = spill_registers();
    let mut regs = [0usize; REG_WORDS];
    if dumped.len() <= REG_WORDS {
        regs[..dumped.len()].copy_from_slice(&dumped);
        return regs;
    }
    // AArch64: keep callee-saved registers plus argument/stack registers.
    const PICK: [usize; REG_WORDS] = [19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 0, 1, 2];
    for (slot, &index) in PICK.iter().enumerate() {
        regs[slot] = dumped[index];
    }
    regs
}

/// Saves the calling thread's stack pointer and registers into `gc`.
///
/// Called before the thread is marked parked, so a collector that observes
/// `parked` under the registry lock is guaranteed to see this context.
fn save_context(gc: &ThreadGc) {
    // Keep the registration in step with the context that is about to park:
    // `stack_bounds` follows the running fiber, so a context saved on a fiber
    // stack cannot be bounded with the thread's native range.
    if let Some((low, high)) = stack_bounds() {
        gc.stack_low.store(low, Ordering::Release);
        gc.stack_high.store(high, Ordering::Release);
    }
    // `marker` lives in this frame, which is deeper than every caller frame;
    // scanning `marker..stack_high` therefore covers the whole live stack.
    let marker: usize = 0;
    gc.saved_sp
        .store((&marker as *const usize) as usize, Ordering::Relaxed);
    let mut slot = gc.saved_regs.lock().unwrap_or_else(|e| e.into_inner());
    *slot = capture_registers();
}

/// Cooperative safepoint (ABI `hydro_safepoint`).
///
/// The fast path is a relaxed GC-request load plus the two pending-work
/// counters; only a pending callback/finalizer or a requested collection
/// leaves the inline code. If a collection is requested, the calling thread
/// saves its context, parks, and waits until the collector has swept and
/// cleared the request. Generated code calls this at every function entry and
/// loop backedge; every allocation and blocking operation calls it too.
#[inline(always)]
pub(crate) fn safepoint() {
    // Callbacks queued by an earlier collection run here: a safepoint is
    // outside every GC lock and generated code's live values are described by
    // the precise shadow stack. Never run them while a collection is trying
    // to stop this thread.
    if GC_REQUESTED.load(Ordering::Relaxed) {
        safepoint_slow();
        return;
    }
    if !weakref_callbacks_pending() && !finalizers_pending() {
        return;
    }
    safepoint_callbacks();
}

/// Set when memory outside the heap has grown enough for a collection, see
/// [`HeapState::external_overdue`].
static EXTERNAL_PRESSURE: AtomicBool = AtomicBool::new(false);

/// [`safepoint`] of generated code, which is also a point where the program
/// could call `gc.collect()`.
#[inline(always)]
pub(crate) fn program_safepoint() {
    if EXTERNAL_PRESSURE.load(Ordering::Relaxed) {
        collect_under_pressure();
    }
    safepoint();
}

#[cold]
#[inline(never)]
fn collect_under_pressure() {
    // The collector clears the flag once it has the new baseline. Clearing it
    // here as well keeps a request alive for at most one attempt when another
    // thread is already collecting.
    EXTERNAL_PRESSURE.store(false, Ordering::Relaxed);
    if !holds_graph_lock() && !exc::pending() && !RUNNING_FINALIZERS.with(Cell::get) {
        let _ = collect();
    }
}

/// Runs queued weakref callbacks and finalizers off the safepoint fast path,
/// then parks if a collection was requested while they ran.
#[cold]
#[inline(never)]
fn safepoint_callbacks() {
    if holds_graph_lock() {
        return;
    }
    if weakref_callbacks_pending() {
        if GC_REQUESTED.load(Ordering::Relaxed) {
            safepoint_slow();
            return;
        }
        run_pending_weakref_callbacks();
        if GC_REQUESTED.load(Ordering::Relaxed) {
            safepoint_slow();
            return;
        }
    }
    if finalizers_pending() {
        if GC_REQUESTED.load(Ordering::Relaxed) {
            safepoint_slow();
            return;
        }
        let _ = run_pending_finalizers();
        if GC_REQUESTED.load(Ordering::Relaxed) {
            safepoint_slow();
        }
    }
}

/// Slow safepoint: save this thread's context, publish roots and park until
/// the requested collection clears the request.
#[cold]
#[inline(never)]
fn safepoint_slow() {
    if holds_graph_lock() {
        return;
    }
    let Some(gc) = current_gc() else {
        return;
    };
    save_context(&gc);
    let mut registry = lock_thread_registry();
    // Re-check under the lock: the previous collector may have finished
    // while the context was being saved. Conversely, a collector that starts
    // after this check waits for the next safepoint, which is always reached
    // before the thread touches the heap again.
    if !GC_REQUESTED.load(Ordering::SeqCst) {
        return;
    }
    // Publish the exact roots of this stopped context before parking; the
    // collector dereferences them only while the thread stays parked.
    roots::publish_current();
    publish_scoped_roots(&gc);
    if !gc.parked.swap(true, Ordering::SeqCst) {
        PARKED.fetch_add(1, Ordering::SeqCst);
    }
    GC_CONDVAR.notify_all();
    while GC_REQUESTED.load(Ordering::SeqCst) {
        registry = GC_CONDVAR.wait(registry).unwrap_or_else(|e| e.into_inner());
    }
    if gc.parked.swap(false, Ordering::SeqCst) {
        PARKED.fetch_sub(1, Ordering::SeqCst);
    }
    GC_CONDVAR.notify_all();
}

/// Marks the calling thread as blocked/parked for the duration of a blocking
/// operation (lock acquisition, `_thread.join`, `time.sleep`).
///
/// An in-flight collection is awaited first, so the thread cannot block while
/// a collector is still waiting for it. The thread then parks: its saved
/// context stays scannable while it sleeps on a lock/condvar/OS wait.
///
/// Contract: from [`blocking_enter`] until [`blocking_leave`] the thread may
/// only wait. It must not allocate a Hydro object, mutate a container or publish
/// an insertion barrier, because a collection treats a parked thread as stopped and
/// will not re-scan the code it runs meanwhile.
///
/// Locking rules: the caller must not hold the heap mutex, the registry mutex,
/// the graph lock or the collector mutex.
pub(crate) fn blocking_enter() {
    if !shared() {
        // Local mode has no collector that could wait for this thread.
        return;
    }
    let Some(gc) = current_gc() else {
        return;
    };
    // Wait out a collection that is already stopping the world.
    safepoint();
    save_context(&gc);
    // Publish the exact roots of the context that is about to block: it may
    // stay parked for a long time and a collection must see its frames.
    roots::publish_current();
    publish_scoped_roots(&gc);
    let _registry = lock_thread_registry();
    // If a collection started between the safepoint and here, the collector
    // either already sees this thread parked (below) or is still waiting for
    // it; parking now satisfies it. The block itself never takes a runtime
    // lock, so this cannot deadlock.
    if !gc.parked.swap(true, Ordering::SeqCst) {
        PARKED.fetch_add(1, Ordering::SeqCst);
    }
    GC_CONDVAR.notify_all();
}

/// Ends a blocking operation. Waits for a running collection to finish before
/// returning to user code, then unparks.
pub(crate) fn blocking_leave() {
    if !shared() {
        return;
    }
    let Some(gc) = current_gc() else {
        return;
    };
    let mut registry = lock_thread_registry();
    while GC_REQUESTED.load(Ordering::SeqCst) {
        registry = GC_CONDVAR.wait(registry).unwrap_or_else(|e| e.into_inner());
    }
    if gc.parked.swap(false, Ordering::SeqCst) {
        PARKED.fetch_sub(1, Ordering::SeqCst);
    }
    GC_CONDVAR.notify_all();
}

/// Runs `wait` parked between [`blocking_enter`] and [`blocking_leave`]; their
/// contract applies to it.
pub(crate) fn blocking<T>(wait: impl FnOnce() -> T) -> T {
    blocking_enter();
    let result = wait();
    blocking_leave();
    result
}

/// Mirrors the calling thread's pending exception value (tagged `i64`) into
/// its registration so parked threads' exception objects stay reachable.
///
/// Local-heap mode has no concurrent collector: the thread-local TLS state is
/// read directly by the only collector, so the mirror is skipped entirely.
#[inline]
pub(crate) fn set_pending_mirror(value: i64) {
    if !shared() {
        return;
    }
    with_current_gc(|gc| gc.pending.store(value, Ordering::Release));
}

/// Mirrors the calling thread's handled-exception stack into its registration
/// so a collector keeps exceptions that only implicit chaining references.
#[inline]
pub(crate) fn set_handled_mirror(values: &[i64]) {
    if !shared() {
        return;
    }
    with_current_gc(|gc| {
        let mut handled = gc
            .handled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        handled.clear();
        handled.extend_from_slice(values);
    });
}

/// Refreshes the shared-mode handler mirror directly from the live and parked
/// handler stacks, reusing the registration vector's capacity.
#[inline]
pub(crate) fn set_handled_mirror_slices(current: &[i64], saved: &[Vec<i64>]) {
    if !shared() {
        return;
    }
    with_current_gc(|gc| {
        let mut handled = gc
            .handled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        handled.clear();
        handled.extend_from_slice(current);
        for stack in saved {
            handled.extend_from_slice(stack);
        }
    });
}

/// Adds `value` to the calling thread's permanent out-of-stack roots so a
/// collection keeps it alive while it is only reachable from Rust-side state
/// (the unittest class registry, the `type()` class caches, the exception
/// class cache).
///
/// A permanent root is append-only for the lifetime of the thread
/// registration and is *not* indexed by [`root_values`]' marker space, so a
/// later [`release_roots`] can never drop it. Re-adding a value is a no-op, so
/// callers may re-root a cached value on every hit without growing the set.
/// For a value whose lifetime ends at an enclosing [`root_values`] marker use
/// [`push_scoped_root`] instead.
/// A no-op outside the runtime, where no collector can run.
pub(crate) fn add_thread_root(value: i64) {
    // Hot paths (`native_class` re-roots a cached class on every hit) add the
    // same few values millions of times. A permanent root is only ever released
    // with its thread or by a heap reset (which bumps the generation), so a
    // per-thread record of what this thread already added makes the repeat
    // O(1) and lock-free instead of a mutex plus a linear scan.
    let generation = generation();
    let known = ROOTED_BY_THREAD.with(|seen| {
        let seen = seen.borrow();
        seen.0 == generation && seen.1.contains(&value)
    });
    if known {
        return;
    }
    let Some(gc) = current_gc() else {
        return;
    };
    {
        let mut roots = gc
            .permanent_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !roots.contains(&value) {
            roots.push(value);
        }
    }
    ROOTED_BY_THREAD.with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.0 != generation {
            seen.0 = generation;
            seen.1.clear();
        }
        seen.1.insert(value);
    });
}

thread_local! {
    /// Permanent roots this thread already added in the recorded heap
    /// generation (see [`add_thread_root`]).
    static ROOTED_BY_THREAD: RefCell<(u64, AddressKeys<i64>)> =
        RefCell::new((0, AddressKeys::default()));
}

/// Pushes `values` onto the calling thread's scoped out-of-stack roots and
/// returns a marker for [`release_roots`]. Used by container builders whose
/// payloads live in Rust heap memory that the conservative collector cannot
/// scan.
///
/// The marker indexes the scoped vector only: it can never release a permanent
/// root added with [`add_thread_root`], nor a persistent root.
#[inline]
pub(crate) fn root_values(values: &[i64]) -> usize {
    with_scoped_roots(|state| {
        if !state.active {
            return 0;
        }
        let start = state.roots.len();
        if !values.is_empty() {
            state.roots.extend_from_slice(values);
        }
        start
    })
}

/// Marks `function` as executing for the duration of its body and roots it in
/// the scoped root stack, returning `(mark, previous_scope)` for
/// [`release_call_scope`].
///
/// The call scope and its root push share one TLS borrow. The scope stays
/// visible to `executing_definition_scope` even outside runtime registration
/// (when the scoped-root vector itself is inactive), matching the separate
/// call-scope stack it replaces.
#[inline]
pub(crate) fn push_call_scope(function: i64) -> (usize, i64) {
    with_scoped_roots(|state| {
        let previous = state.scope;
        state.scope = function;
        let mark = if state.active {
            let mark = state.roots.len();
            state.roots.push(function);
            mark
        } else {
            0
        };
        (mark, previous)
    })
}

/// Leaves the innermost call scope and releases the rooted function value.
///
/// `mark` and `previous` must be the values returned by the matching
/// [`push_call_scope`].
#[inline]
pub(crate) fn release_call_scope(mark: usize, previous: i64) {
    with_scoped_roots(|state| {
        state.scope = previous;
        if state.active && mark < state.roots.len() {
            state.roots.truncate(mark);
        }
    })
}

/// The innermost executing Python function value on this thread.
#[inline]
pub(crate) fn current_call_scope() -> Option<i64> {
    with_scoped_roots(|state| {
        let scope = state.scope;
        (scope != crate::value::NONE).then_some(scope)
    })
}

/// Remembers `value` as one of the calling thread's most recently created
/// native objects.
///
/// Native class builders create dozens of functions in a loop and collect them
/// into a Rust `Vec` (invisible to the conservative scan) before the class
/// exists; a collection between two allocations would free the earlier ones.
/// The last [`RECENT_ROOTS`] objects stay rooted, which covers every such
/// builder without a marker per site. The ring lives outside the runtime's
/// active registration: inactive entries are ignored by snapshots and
/// registration/reset clear the ring.
#[inline]
pub(crate) fn note_recent(value: i64) {
    RECENT_ROOTS_RING.with(|ring| {
        let (slots, next) = ring;
        let slot = next.get() & (RECENT_ROOTS - 1);
        // Stored complemented: thread-local storage of a spawned thread sits
        // inside the stack range the conservative scan walks, and a plain
        // pointer here would pin every recent object for *every* collection,
        // explicit ones included.
        // SAFETY: `RECENT_ROOTS` is a power of two, so the mask keeps `slot`
        // strictly below `slots.len()`.
        unsafe { slots.get_unchecked(slot) }.set(!value);
        next.set((slot + 1) & (RECENT_ROOTS - 1));
    });
}

/// Clears the recent-allocation ring and restarts it at slot 0.
fn reset_recent_roots() {
    RECENT_ROOTS_RING.with(|ring| {
        let (slots, next) = ring;
        for slot in slots.iter() {
            slot.set(!1);
        }
        next.set(0);
    });
}

/// Appends the recent-allocation ring to `out`, newest slot order preserved.
fn extend_recent_roots(out: &mut Vec<i64>) {
    RECENT_ROOTS_RING.with(|ring| {
        let (slots, _) = ring;
        out.extend(slots.iter().map(|slot| !slot.get()));
    });
}

/// Pushes a single `value` onto the calling thread's scoped out-of-stack
/// roots.
///
/// Use this — not [`add_thread_root`] — for a value that only has to live
/// until the enclosing [`root_values`] marker is released (a temporary in a
/// native helper). The permanent vector is never touched, so nested cache
/// roots are safe. A no-op outside the runtime.
#[inline(always)]
pub(crate) fn push_scoped_root(value: i64) {
    with_scoped_roots(|state| {
        if state.active {
            state.roots.push(value);
        }
    });
}

/// Pushes every value in `values` onto the calling thread's scoped
/// out-of-stack roots in one TLS borrow.
///
/// Only callers whose values are all protected by the recent-object ring until
/// they are parked here may leave a batch larger than 1 unrooted; see
/// [`SCOPED_ROOT_BATCH`].
#[inline(always)]
pub(crate) fn push_scoped_roots(values: &[i64]) {
    with_scoped_roots(|state| {
        if state.active {
            state.roots.extend_from_slice(values);
        }
    });
}

/// Drops the scoped roots added since `start`.
///
/// Only the scoped vector is touched: permanent roots (and persistent slots)
/// live elsewhere and cannot be truncated by a marker, however old.
#[inline]
pub(crate) fn release_roots(start: usize) {
    with_scoped_roots(|state| {
        if state.active && start < state.roots.len() {
            state.roots.truncate(start);
        }
    });
}

/// Test-only: number of scoped roots (`root_values`) held by the calling
/// thread's registration.
#[cfg(test)]
pub(crate) fn scoped_root_count() -> usize {
    with_scoped_roots(|state| if state.active { state.roots.len() } else { 0 })
}

/// Test-only: number of permanent roots (`add_thread_root`) held by the
/// calling thread's registration.
#[cfg(test)]
pub(crate) fn permanent_root_count() -> usize {
    current_gc().map_or(0, |gc| {
        gc.permanent_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    })
}

/// Test-only: whether `value` is a scoped root of the calling thread.
#[cfg(test)]
pub(crate) fn scoped_root_contains(value: i64) -> bool {
    with_scoped_roots(|state| state.active && state.roots.contains(&value))
}

/// Test-only: whether `value` is a permanent root of the calling thread.
#[cfg(test)]
pub(crate) fn permanent_root_contains(value: i64) -> bool {
    current_gc().is_some_and(|gc| {
        gc.permanent_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&value)
    })
}

/// Registers a persistent root and returns its stable slot index.
///
/// A persistent root keeps `value` reachable from every subsequent
/// collection until the slot is overwritten, removed, the owning thread
/// exits or [`reset`] runs. It is the right tool for Rust-side owners that
/// outlive a single call (the asyncio event loop's scheduled tasks) and that
/// generated frames cannot describe.
///
/// Returns `usize::MAX` outside the runtime, where no collector can run.
/// The function never allocates a Hydro object and takes no heap lock.
pub(crate) fn add_persistent_root(value: i64) -> usize {
    let Some(gc) = current_gc() else {
        return usize::MAX;
    };
    let mut persistent = gc
        .persistent
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let slot = persistent.len();
    persistent.push(value);
    slot
}

/// Overwrites the persistent root in `slot`.
///
/// `value` may be tagged `None` to drop the root without releasing the slot.
/// Out-of-range slots (a malformed or stale handle) are ignored with a debug
/// assertion: a bad slot must never corrupt the registry.
pub(crate) fn set_persistent_root(slot: usize, value: i64) {
    let Some(gc) = current_gc() else {
        return;
    };
    let mut persistent = gc
        .persistent
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match persistent.get_mut(slot) {
        Some(entry) => *entry = value,
        None => debug_assert!(false, "set_persistent_root: slot {slot} out of range"),
    }
}

/// Removes the persistent root in `slot`.
///
/// The slot stops retaining its value immediately; trailing empty slots are
/// trimmed so a push after the last removal reuses their index. Like
/// [`set_persistent_root`], an out-of-range slot is ignored (debug
/// assertion). Never dereferences the tagged value.
pub(crate) fn remove_persistent_root(slot: usize) {
    let Some(gc) = current_gc() else {
        return;
    };
    let mut persistent = gc
        .persistent
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match persistent.get_mut(slot) {
        Some(entry) => *entry = crate::value::NONE,
        None => {
            debug_assert!(false, "remove_persistent_root: slot {slot} out of range");
            return;
        }
    }
    while persistent.last() == Some(&crate::value::NONE) {
        persistent.pop();
    }
}

/// Removes the persistent root in `slot` when it still holds `value`.
///
/// Owners whose root was created on one thread may be released after the
/// registration was cleared (thread exit or a program reset), so the slot may
/// belong to a newer root. Comparing the tagged value prevents releasing
/// somebody else's root; a mismatched or out-of-range slot is ignored instead
/// of tripping the debug assertion.
pub(crate) fn release_persistent_root(slot: usize, value: i64) {
    let Some(gc) = current_gc() else {
        return;
    };
    let mut persistent = gc
        .persistent
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if persistent.get(slot).copied() != Some(value) {
        return;
    }
    persistent[slot] = crate::value::NONE;
    while persistent.last() == Some(&crate::value::NONE) {
        persistent.pop();
    }
}

/// Process-wide roots owned by thread-independent runtime state.
///
/// Interned literals, built-in classes and similar caches live in Rust maps the
/// collector cannot scan. Unlike a thread registration, they outlive the thread
/// that created them and are visible from every thread, so the values they
/// reference need a root that no thread exit removes. Every collection marks
/// this list; [`clear_global_roots`] drops it at program start.
///
/// The list only grows. A value that can be replaced (a module global, a
/// thread's object) must not go here: [`mark_global_roots`] reads those from
/// the tables that own them.
static GLOBAL_ROOTS: LazyLock<Mutex<Vec<i64>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Locks the process-wide root list, ignoring poisoning (the list stays a
/// valid set of tagged values either way).
fn lock_global_roots() -> MutexGuard<'static, Vec<i64>> {
    GLOBAL_ROOTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Roots `value` for the rest of the run, independent of any thread
/// registration.
///
/// The root is removed only by [`clear_global_roots`], so this is for values
/// that are created once.
/// Takes no heap lock, so it is safe from inside allocation paths.
pub(crate) fn add_global_root(value: i64) {
    lock_global_roots().push(value);
}

/// Drops every process-wide root (a fresh program run). Called by
/// `globals::reset` once the map that owned them is empty.
pub(crate) fn clear_global_roots() {
    lock_global_roots().clear();
}

/// Marks the process-wide roots.
///
/// The list is read under its own lock; `mark_word` never calls back into
/// [`add_global_root`], so the lock is safe to hold for the walk.
fn mark_global_roots(addresses: &AddressSet) {
    let roots = lock_global_roots();
    for &root in roots.iter() {
        mark_word(root as usize, addresses);
    }
    drop(roots);
    crate::core::globals::for_each_value(|value| mark_word(value as usize, addresses));
    crate::modules::threading::for_each_thread_object(|value| {
        mark_word(value as usize, addresses);
    });
}

/// Whether `value` is currently installed as a process-wide root; test-only
/// support for the module-global reset assertion.
#[cfg(test)]
pub(crate) fn global_root_contains(value: i64) -> bool {
    let mut found = lock_global_roots().contains(&value);
    crate::core::globals::for_each_value(|bound| found |= bound == value);
    found
}

/// Locks the shared heap, ignoring poisoning: a panic in user code must not
/// make the process unable to allocate. The registry is always consistent
/// because no user code runs while the lock is held.
fn lock_global() -> MutexGuard<'static, HeapState> {
    GLOBAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[inline(always)]
fn shared() -> bool {
    SHARED.load(Ordering::Acquire)
}

/// Whether the process-wide shared heap is active (after the first `_thread`).
pub(crate) fn is_shared() -> bool {
    shared()
}

/// Whether the process-wide heap (and therefore concurrent marking) is
/// active. Container mutations can skip the graph lock entirely before the
/// first thread is spawned: the local collector only runs on the same thread,
/// so no marker can observe a payload concurrently.
pub(crate) fn shared_mode() -> bool {
    shared()
}

/// Collector configuration read from the environment.
struct GcConfig {
    /// Threshold the heap starts with: the explicit pin, or the floor when
    /// the controller is adaptive.
    threshold: usize,
    /// Whether the adaptive controller adjusts the threshold after each
    /// collection. False for an explicit `HYDRO_GC_THRESHOLD`, for
    /// `HYDRO_GC_ADAPTIVE=0`, and in stress mode (which ignores it anyway).
    adaptive: bool,
    /// Lower bound of an adaptive adjustment (always [`DEFAULT_THRESHOLD`]).
    min_threshold: usize,
    /// Upper bound of an adaptive adjustment.
    max_threshold: usize,
    /// Target share of wall time spent collecting, percent.
    target_overhead_percent: u32,
    /// Collect before every allocation (`HYDRO_GC_STRESS=1`).
    stress: bool,
}

/// Reads the collector configuration. Defensive: malformed values fall back
/// to the defaults and an unusable threshold is ignored.
///
/// `HYDRO_GC_THRESHOLD` is an explicit pin: when it parses, the threshold is
/// exactly that value and adaptation is disabled. Otherwise the threshold
/// starts at [`DEFAULT_THRESHOLD`] and the controller tunes it between that
/// floor and `HYDRO_GC_MAX_THRESHOLD` (default [`DEFAULT_MAX_THRESHOLD`])
/// toward `HYDRO_GC_OVERHEAD_PERCENT` (default
/// [`DEFAULT_TARGET_OVERHEAD_PERCENT`], accepted 1..=50).
fn read_config() -> GcConfig {
    let explicit = std::env::var("HYDRO_GC_THRESHOLD")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok());
    let adaptive_enabled = std::env::var("HYDRO_GC_ADAPTIVE")
        .map(|value| value.trim() != "0")
        .unwrap_or(true);
    let max_threshold = std::env::var("HYDRO_GC_MAX_THRESHOLD")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_MAX_THRESHOLD)
        .max(DEFAULT_THRESHOLD);
    let target_overhead_percent = std::env::var("HYDRO_GC_OVERHEAD_PERCENT")
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|percent| (1..=50).contains(percent))
        .unwrap_or(DEFAULT_TARGET_OVERHEAD_PERCENT);
    let stress = std::env::var("HYDRO_GC_STRESS")
        .map(|value| value.trim() == "1")
        .unwrap_or(false);
    GcConfig {
        threshold: explicit.unwrap_or(DEFAULT_THRESHOLD),
        adaptive: explicit.is_none() && adaptive_enabled && !stress,
        min_threshold: DEFAULT_THRESHOLD,
        max_threshold,
        target_overhead_percent,
        stress,
    }
}

/// Desired adjustment factor for one sample, in thousandths.
///
/// `total_us` is the collection work and `interval_us` the wall time between
/// two completed collections, so `total/interval` is the collected overhead.
/// The factor is `ratio / target`, clamped to 0.75..=1.5. Integer arithmetic
/// only: the ratio is scaled by 10^5 and the target by 10^3, which keeps the
/// division exact for every realistic duration.
fn adaptive_factor(total_us: u64, interval_us: u64, target_percent: u32) -> u128 {
    debug_assert!(interval_us > 0);
    debug_assert!(target_percent > 0);
    // total/interval / (target/100), in 1/1000 units.
    let factor = (total_us as u128)
        .saturating_mul(100 * FACTOR_SCALE)
        .checked_div((interval_us as u128).saturating_mul(target_percent as u128))
        .unwrap_or(MAX_FACTOR);
    factor.clamp(MIN_FACTOR, MAX_FACTOR)
}

/// One step of the adaptive threshold controller.
///
/// Pure and deterministic (no clock, no environment), so the policy can be
/// unit-tested in isolation. Returns `current` unchanged for a too-short
/// sample or when the overhead is already within 10% of the target; otherwise
/// scales it by [`adaptive_factor`] and clamps to `min..=max`.
fn adapt_threshold(
    current: usize,
    min: usize,
    max: usize,
    target_percent: u32,
    total_us: u64,
    interval_us: u64,
) -> usize {
    let max = max.max(min);
    if interval_us < MIN_ADAPTIVE_INTERVAL_US {
        return current;
    }
    let current = current.clamp(min, max);
    let factor = adaptive_factor(total_us, interval_us, target_percent);
    // At most 10% off target: leave the threshold alone to avoid churn
    // between collections that are only marginally over or under budget.
    if factor.abs_diff(FACTOR_SCALE) <= FACTOR_DEAD_ZONE {
        return current;
    }
    // Round half up, then clamp. The clamp happens in u128 so a huge current
    // value can never overflow the cast.
    let scaled = (current as u128 * factor + FACTOR_SCALE / 2) / FACTOR_SCALE;
    scaled.clamp(min as u128, max as u128) as usize
}

/// Whether strict precise-root mode is active (`HYDRO_GC_PRECISE=1`).
///
/// Read on every collection (not cached) so a test or an embedding process
/// can switch modes without restarting the runtime; the lookup is off the
/// mutator fast path. See the module documentation for the exact root set
/// that survives in each mode.
pub(crate) fn precise_mode() -> bool {
    std::env::var("HYDRO_GC_PRECISE")
        .map(|value| value.trim() == "1")
        .unwrap_or(false)
}

/// Whether precise frames/ranges participate in collection (default) or the
/// collector ignores them and falls back to conservative scanning (`0`).
pub(crate) fn precise_enabled() -> bool {
    !std::env::var("HYDRO_GC_PRECISE")
        .map(|value| value.trim() == "0")
        .unwrap_or(false)
}

thread_local! {
    /// Set while `gc.collect()` runs on this thread.
    ///
    /// An explicit collection from Python must be exact: conservative scanning
    /// below the innermost generated frame also sees stack words left over by
    /// *returned* runtime calls, which retain garbage the program can no
    /// longer reach (`gc.collect()` after a comprehension keeps the iterated
    /// list alive in a debug build). Native callers keep the conservative
    /// fallback; a program driving generated frames has precise roots for
    /// every live value.
    static EXPLICIT_COLLECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// Set while this thread collects because an allocation found the heap
    /// over its threshold (see [`allocate`]); only then is the recent-roots
    /// ring part of the roots.
    static IN_ALLOC_COLLECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Starts an explicit collection: conservative scans are disabled while a
/// generated frame is active on this thread (see [`EXPLICIT_COLLECT`]).
pub(crate) fn enter_explicit_collect() -> bool {
    EXPLICIT_COLLECT.with(|flag| flag.replace(true))
}

/// Restores the collection kind saved by [`enter_explicit_collect`].
pub(crate) fn exit_explicit_collect(previous: bool) {
    EXPLICIT_COLLECT.with(|flag| flag.set(previous));
}

/// Whether this collection must skip the conservative stack/register scan.
/// Runs an explicit collection (`gc.collect()`): conservative scans are
/// disabled while the calling thread is inside generated code.
pub(crate) fn collect_explicit() -> i64 {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            exit_explicit_collect(self.0);
        }
    }
    let _restore = Restore(enter_explicit_collect());
    collect()
}

fn strict_scans() -> bool {
    if precise_mode() {
        return true;
    }
    if !EXPLICIT_COLLECT.with(std::cell::Cell::get) {
        return false;
    }
    roots::snapshot_current()
        .frames()
        .iter()
        .any(|frame| frame.sp != 0)
}

/// Allocates a heap object, registers it and returns its tagged value.
///
/// In shared mode the caller first reaches a safepoint (so it can be parked
/// by a concurrent collector), then takes the heap lock **once** for both the
/// collection policy check and the registration. Only when a collection is
/// due is the lock released first: the collection then runs *before* the new
/// object exists, so the sweep can never observe an unreferenced half-created
/// object, and the lock is re-acquired afterwards to register.
///
/// An object born grey during a concurrent mark is queued on the worklist
/// *after* the heap lock is released. Queueing is a notification, not state
/// the sweep reads: the object is already registered and grey, and the final
/// rescan re-queues every grey object a race could have left unqueued. So the
/// hottest lock never waits on the worklist lock.
pub(crate) fn allocate(kind: u32, data: ObjData) -> i64 {
    allocate_via(move |pool| pool.allocate(kind, data))
}

/// Allocates an object of `kind` whose payload type is `T`, moving only the
/// payload instead of the whole [`ObjData`] enum (472 bytes): a `float` is 8
/// bytes of payload, and the three by-value hand-offs of the enum used to
/// dominate its cost.
#[inline]
pub(crate) fn allocate_typed<T>(kind: u32, value: T) -> i64 {
    allocate_via(move |pool| pool.allocate_typed(kind, value))
}

/// Allocates an instance with native fields, see
/// [`ObjectPool::allocate_native_instance`].
pub(crate) fn allocate_native_instance(value: crate::value::NativeInstance) -> i64 {
    allocate_via(move |pool| pool.allocate_native_instance(value))
}

/// Allocates a plain `KIND_FLOAT` object.
///
/// Specialised equivalent of [`allocate_typed`] for the exact float payload:
/// it performs the same collection policy, registration and recent-root
/// bookkeeping steps in the same order, but reaches
/// [`ObjectPool::allocate_float`] directly instead of routing through the
/// closure-based generic helpers. Local mode registers without a `MARKING`
/// load or worklist hand-off (the local collector marks synchronously);
/// shared mode keeps the safepoint, lock, `MARKING` gating and optional
/// worklist push.
#[inline]
pub(crate) fn allocate_float(value: f64) -> i64 {
    if shared() {
        allocate_float_shared(value)
    } else {
        allocate_float_local(value)
    }
}

#[cold]
#[inline(never)]
fn allocate_float_shared(value: f64) -> i64 {
    safepoint();
    let mut heap = lock_global();
    if heap.collection_due() {
        // The collector takes the heap lock itself (registry snapshots,
        // sweep partition), so it can never run under this guard.
        drop(heap);
        // Another collector may be running; it then skips (returns 0),
        // which is fine: that collector will reclaim the garbage.
        IN_ALLOC_COLLECT.with(|flag| flag.set(true));
        let _ = collect_shared(None);
        IN_ALLOC_COLLECT.with(|flag| flag.set(false));
        // A collection may have started between the policy check and the
        // allocation; park before touching the heap again.
        safepoint();
        heap = lock_global();
    }
    let (tagged, pending) = register_float_locked(&mut heap, value);
    drop(heap);
    if let Some(addr) = pending {
        push_work(addr);
    }
    // Native code routinely keeps freshly built values in a Rust `Vec`
    // (tuple parts, list items) the collector cannot scan while it makes
    // the next allocation, which may start a collection. Remembering the
    // newest objects as roots makes that pattern safe by construction.
    note_recent(tagged);
    tagged
}

#[cold]
#[inline(never)]
fn collect_local_after_alloc(heap: &mut HeapState, extra_root: i64) -> usize {
    IN_ALLOC_COLLECT.with(|flag| flag.set(true));
    let freed = collect_state(heap, Some(extra_root));
    IN_ALLOC_COLLECT.with(|flag| flag.set(false));
    freed
}

#[cold]
#[inline(never)]
fn allocate_float_local_cold(cell: &RefCell<HeapState>, value: f64) -> i64 {
    let mut heap = cell.borrow_mut();
    let tagged = register_float_local(&mut heap, value);
    // Earlier allocations stay rooted for the collection below.
    if heap.collection_due() {
        let _ = collect_local_after_alloc(&mut heap, tagged);
    }
    note_recent(tagged);
    tagged
}

#[inline(always)]
fn allocate_float_local(value: f64) -> i64 {
    // SAFETY: heap_cell_ptr points at this thread's HEAP RefCell for this thread's lifetime.
    let cell = unsafe { &*heap_cell_ptr() };
    let mut heap = cell.borrow_mut();
    // Rule out every fallback before mutating the heap. A cold fallback
    // performs the full register/collect/note sequence in its original order.
    let ready = match heap.pool.peek_float_ready() {
        Some(ready) => ready,
        None => {
            drop(heap);
            return allocate_float_local_cold(cell, value);
        }
    };
    let header_raw = ready.header_addr();
    let page_key = AddressSet::split(header_raw).0;
    if heap.objects.len() == heap.objects.capacity()
        || header_raw == 0
        || heap.addresses.last.0 != page_key
        || heap.collection_due_after_one()
    {
        drop(heap);
        return allocate_float_local_cold(cell, value);
    }

    // SAFETY: `ready` came from `peek_float_ready()` on this pool with no
    // intervening allocation, so both cells are still ready to hand out.
    let header = unsafe { heap.pool.allocate_float_ready_with(ready, value) };
    let addr = header as usize;
    debug_assert_eq!(
        addr & TAG_MASK as usize,
        0,
        "heap object not 8-byte aligned"
    );
    debug_assert_eq!(
        addr, header_raw,
        "ready float allocation did not use the peeked header"
    );

    let len = heap.objects.len();
    // SAFETY: the capacity precheck proved `len < capacity`, so there is an
    // uninitialised slot at `len`, and updating the length keeps the vector
    // consistent with the element just written.
    unsafe {
        std::ptr::write(heap.objects.as_mut_ptr().add(len), header);
        heap.objects.set_len(len + 1);
    }

    // SAFETY: the page-key precheck proved `addresses.last` caches the page
    // for `addr`'s key (the allocation returned the peeked header address).
    unsafe {
        heap.addresses.insert_cached(addr);
    }

    let tagged = (addr as i64) | TAG_HEAP;
    count_local_allocation();
    note_recent(tagged);
    tagged
}

/// Allocates a `KIND_STR` object holding an inline string.
///
/// `bytes.len()` must be at most the inline string capacity; the pool copies
/// exactly the written bytes into an in-place `StrData` payload and installs
/// the fast-view fields directly.
#[inline]
pub(crate) fn allocate_str_inline(bytes: &[u8], ascii: bool, char_len: usize) -> i64 {
    allocate_via(move |pool| unsafe { pool.allocate_str_inline(bytes, ascii, char_len) })
}

/// Whether a native batch operation may defer collection checks to the next
/// allocation: local heap, not in stress mode. Shared heaps keep the checks
/// so concurrent marking still stops mutators at allocation safepoints.
#[inline]
pub(crate) fn can_defer_collection() -> bool {
    if shared() {
        return false;
    }
    HEAP.with(|cell| !cell.borrow().stress)
}

/// Local-heap allocation that registers the object but skips the collection
/// check. Used only when the caller roots every produced value and the whole
/// batch belongs to the returned result, so deferring the collection to the
/// next ordinary allocation cannot delay reclamation of garbage created here.
#[inline]
fn allocate_deferred_local<T>(kind: u32, value: T) -> i64 {
    HEAP.with(|cell| {
        let mut heap = cell.borrow_mut();
        let raw = heap.pool.allocate_typed(kind, value);
        let (tagged, pending) = finish_registration(&mut heap, raw);
        if let Some(addr) = pending {
            push_work(addr);
        }
        drop(heap);
        note_recent(tagged);
        tagged
    })
}

pub(crate) fn allocate_typed_deferred<T>(kind: u32, value: T) -> i64 {
    allocate_deferred_local(kind, value)
}

/// Deferred inline-string allocation matching [`allocate_str_inline`], with
/// the same root/registration contract as [`allocate_typed_deferred`].
#[inline]
pub(crate) fn allocate_str_inline_deferred(bytes: &[u8], ascii: bool, char_len: usize) -> i64 {
    HEAP.with(|cell| {
        let mut heap = cell.borrow_mut();
        let raw = unsafe { heap.pool.allocate_str_inline(bytes, ascii, char_len) };
        let (tagged, pending) = finish_registration(&mut heap, raw);
        if let Some(addr) = pending {
            push_work(addr);
        }
        drop(heap);
        note_recent(tagged);
        tagged
    })
}

/// Allocates a `KIND_STR` object holding the concatenation of two inline
/// slices (`first.len() + second.len()` within the inline capacity).
#[inline]
pub(crate) fn allocate_str_inline_parts(
    first: &[u8],
    second: &[u8],
    ascii: bool,
    char_len: usize,
) -> i64 {
    allocate_via(move |pool| unsafe {
        pool.allocate_str_inline_parts(first, second, ascii, char_len)
    })
}

/// Allocates a `KIND_STR` object whose payload owns `text`.
#[inline]
pub(crate) fn allocate_str_heap(text: String, ascii: bool, char_len: usize) -> i64 {
    allocate_via(move |pool| pool.allocate_str_heap(text, ascii, char_len))
}

/// Shared body of [`allocate`] and [`allocate_typed`]; `make` creates the
/// object in the pool once the heap is locked (or borrowed).
#[inline(always)]
fn allocate_via<F: FnOnce(&mut alloc::ObjectPool) -> *mut HydroObj>(make: F) -> i64 {
    if shared() {
        allocate_via_shared(make)
    } else {
        allocate_via_local(make)
    }
}

#[cold]
#[inline(never)]
fn allocate_via_shared<F: FnOnce(&mut alloc::ObjectPool) -> *mut HydroObj>(make: F) -> i64 {
    safepoint();
    let mut heap = lock_global();
    if heap.collection_due() {
        // The collector takes the heap lock itself (registry snapshots,
        // sweep partition), so it can never run under this guard.
        drop(heap);
        // Another collector may be running; it then skips (returns 0),
        // which is fine: that collector will reclaim the garbage.
        IN_ALLOC_COLLECT.with(|flag| flag.set(true));
        let _ = collect_shared(None);
        IN_ALLOC_COLLECT.with(|flag| flag.set(false));
        // A collection may have started between the policy check and the
        // allocation; park before touching the heap again.
        safepoint();
        heap = lock_global();
    }
    let (tagged, pending) = register_box_locked_via(&mut heap, make);
    drop(heap);
    if let Some(addr) = pending {
        push_work(addr);
    }
    // Native code routinely keeps freshly built values in a Rust `Vec`
    // (tuple parts, list items) the collector cannot scan while it makes
    // the next allocation, which may start a collection. Remembering the
    // newest objects as roots makes that pattern safe by construction.
    note_recent(tagged);
    tagged
}

#[inline(always)]
fn allocate_via_local<F: FnOnce(&mut alloc::ObjectPool) -> *mut HydroObj>(make: F) -> i64 {
    let cell = unsafe { &*heap_cell_ptr() };
    let mut heap = cell.borrow_mut();
    let tagged = register_box_local_via(&mut heap, make);
    // Earlier allocations stay rooted for the collection below.
    if heap.collection_due() {
        let _ = collect_local_after_alloc(&mut heap, tagged);
    }
    note_recent(tagged);
    tagged
}

/// Creates the object in `heap`'s slab pool and inserts it into the registry.
///
/// The object is registered before its tagged value is returned, and the
/// caller passes that value explicitly as a root to any collection triggered
/// below, so the object cannot be freed before the caller sees it.
///
/// While a concurrent mark is in progress the fresh object is born grey and
/// queued: it may already have children (e.g. a list filled right after
/// creation) and the marker must not sweep it before they are traced. Used by
/// the thread-local heap and by the tests, where the queueing lock hand-off
/// costs nothing; [`allocate`] uses [`register_box_locked`] instead and
/// queues after releasing the heap lock.
fn register_box(heap: &mut HeapState, kind: u32, data: ObjData) -> i64 {
    let (tagged, pending) = register_box_locked(heap, kind, data);
    if let Some(addr) = pending {
        push_work(addr);
    }
    tagged
}

/// Registers one object and reports whether it must be queued on the worklist.
///
/// Returns the tagged value and, when a concurrent mark is running, the
/// address the caller must hand to [`push_work`] **after** releasing `heap`;
/// `heap` must therefore be the caller's live guard. Holding the guard across
/// the pool insertion, the registry append and the address-index insert makes
/// the whole registration atomic with respect to the collector:
///
/// * the object is in `objects` and `addresses` before its tagged value is
///   returned, so the sweep, the conservative lookup and the partition all
///   see it;
/// * `MARKING` is read under the same lock that the collector's stage E holds
///   while it whitens every registered object and clears `MARKING`, so the
///   object is either grey with a queue notification owed by this caller, or
///   white after a reset that made every registered object white again.
///
/// This is the shared-mode registration contract; local mode uses
/// [`register_box_local_via`] and [`register_float_local`], where the local
/// collector sweeps and marks synchronously and `MARKING` is never set.
///
/// A caller that drops the guard without queueing `Some` address leaves the
/// object grey but unqueued; the final rescan re-queues exactly that case.
fn register_box_locked(heap: &mut HeapState, kind: u32, data: ObjData) -> (i64, Option<usize>) {
    register_box_locked_via(heap, move |pool| pool.allocate(kind, data))
}

/// Registers one freshly allocated plain float in the local heap.
///
/// Local mode has no concurrent collector, so the local collector never sets
/// `MARKING`; the shared-mode `MARKING` gating and worklist hand-off belong
/// only to [`register_float_locked`]. This is the allocation hot path for
/// local mode: allocate, append, insert the address and return the tagged
/// value with no `MARKING` load and no `Option`.
#[inline(always)]
fn register_float_local(heap: &mut HeapState, value: f64) -> i64 {
    let raw = heap.pool.allocate_float(value);
    count_local_allocation();
    let addr = raw as usize;
    debug_assert_eq!(
        addr & TAG_MASK as usize,
        0,
        "heap object not 8-byte aligned"
    );
    heap.objects.push(raw);
    heap.addresses.insert(addr);
    (addr as i64) | TAG_HEAP
}

/// Registers one freshly allocated plain float in `heap`.
///
/// Mirrors [`register_box_locked_via`]'s steps exactly without the generic
/// closure hand-off: allocate in the pool, append to the registry, insert the
/// address, then let `MARKING` decide whether the caller owes a worklist push.
#[inline(always)]
fn register_float_locked(heap: &mut HeapState, value: f64) -> (i64, Option<usize>) {
    let raw = heap.pool.allocate_float(value);
    count_shared_allocation();
    let addr = raw as usize;
    debug_assert_eq!(
        addr & TAG_MASK as usize,
        0,
        "heap object not 8-byte aligned"
    );
    heap.objects.push(raw);
    heap.addresses.insert(addr);
    // `MARKING` is read while the heap lock is held (see the contract above).
    // A fresh header is white, so this transition normally happens; the CAS
    // result is still the authority, because a barrier that coloured and
    // queued this cell already owns its worklist entry.
    let pending = if MARKING.load(Ordering::Acquire) && mark_grey_unqueued(addr) {
        Some(addr)
    } else {
        None
    };
    ((addr as i64) | TAG_HEAP, pending)
}

/// [`register_box_locked_via`]'s local-mode fast path with the pool insertion
/// supplied by the caller: same registration steps, no `MARKING` load, no
/// `Option`, and no worklist hand-off because the local collector marks and
/// sweeps synchronously.
#[inline(always)]
fn register_box_local_via<F: FnOnce(&mut alloc::ObjectPool) -> *mut HydroObj>(
    heap: &mut HeapState,
    make: F,
) -> i64 {
    let raw = make(&mut heap.pool);
    count_local_allocation();
    let addr = raw as usize;
    debug_assert_eq!(
        addr & TAG_MASK as usize,
        0,
        "heap object not 8-byte aligned"
    );
    heap.objects.push(raw);
    heap.addresses.insert(addr);
    (addr as i64) | TAG_HEAP
}

/// [`register_box_locked`] with the pool insertion supplied by the caller.
#[inline(always)]
fn register_box_locked_via<F: FnOnce(&mut alloc::ObjectPool) -> *mut HydroObj>(
    heap: &mut HeapState,
    make: F,
) -> (i64, Option<usize>) {
    let raw = make(&mut heap.pool);
    finish_registration(heap, raw)
}

/// Completes registration of an object `make` already created in `heap.pool`.
///
/// The object is appended to `objects` and inserted into `addresses` before
/// the tagged handle is returned; the `MARKING` transition happens under the
/// same heap lock, matching [`register_box_locked`] exactly.
#[inline(always)]
fn finish_registration(heap: &mut HeapState, raw: *mut HydroObj) -> (i64, Option<usize>) {
    if shared() {
        count_shared_allocation();
    } else {
        count_local_allocation();
    }
    let addr = raw as usize;
    debug_assert_eq!(
        addr & TAG_MASK as usize,
        0,
        "heap object not 8-byte aligned"
    );
    heap.objects.push(raw);
    heap.addresses.insert(addr);
    // `MARKING` is read while the heap lock is held (see the contract above).
    // A fresh header is white, so this transition normally happens; the CAS
    // result is still the authority, because a barrier that coloured and
    // queued this cell already owns its worklist entry.
    let pending = if MARKING.load(Ordering::Acquire) && mark_grey_unqueued(addr) {
        Some(addr)
    } else {
        None
    };
    ((addr as i64) | TAG_HEAP, pending)
}

/// Number of currently registered (live) objects.
pub(crate) fn objects() -> usize {
    if shared() {
        lock_global().objects.len()
    } else {
        HEAP.with(|cell| cell.borrow().objects.len())
    }
}

/// Tagged values of every registered live object.
///
/// The heap keeps its allocation registry as raw cells; `gc` needs the
/// ordinary tagged handles to enumerate objects (`gc.get_objects`,
/// `gc.get_referrers`, `gc.freeze`). The values are not rooted: a caller that
/// allocates must root them first, exactly like any other tagged value. No
/// Hydro allocation happens while this function runs, so the snapshot cannot
/// go stale before it is returned.
pub(crate) fn live_object_values() -> Vec<i64> {
    let mut values = Vec::new();
    if shared() {
        let heap = lock_global();
        values.reserve(heap.objects.len());
        for &raw in &heap.objects {
            values.push((raw as usize as i64) | TAG_HEAP);
        }
    } else {
        HEAP.with(|cell| {
            let heap = cell.borrow();
            values.reserve(heap.objects.len());
            for &raw in &heap.objects {
                values.push((raw as usize as i64) | TAG_HEAP);
            }
        });
    }
    values
}

/// Sets the generation-0 collection threshold and pins it by disabling the
/// adaptive controller, matching `gc.set_threshold`'s observable effect.
pub(crate) fn set_collection_threshold(threshold: usize) {
    let threshold = threshold.max(1);
    if shared() {
        let mut heap = lock_global();
        heap.threshold = threshold;
        heap.refresh_object_limit();
        heap.adaptive = false;
    } else {
        HEAP.with(|cell| {
            let mut heap = cell.borrow_mut();
            heap.threshold = threshold;
            heap.refresh_object_limit();
            heap.adaptive = false;
        });
    }
}

/// The current heap's effective threshold and whether the adaptive
/// controller drives it. Mirrors [`objects`]' local/shared split.
fn current_threshold() -> (usize, bool) {
    if shared() {
        let heap = lock_global();
        (heap.threshold, heap.adaptive)
    } else {
        HEAP.with(|cell| {
            let heap = cell.borrow();
            (heap.threshold, heap.adaptive)
        })
    }
}

/// Migrates the calling thread's heap into the process-wide shared heap and
/// switches every future allocation/collection to it. Idempotent.
///
/// Called by `_thread.start_new_thread` before the new thread exists, so the
/// migration cannot race with an allocation. After this call the local heap is
/// empty and stays unused for the rest of the process.
pub(crate) fn enable_shared() {
    if shared() {
        return;
    }
    let mut global_heap = lock_global();
    if shared() {
        return;
    }
    let local_allocations = LOCAL_ALLOCATIONS.with(|count| count.replace(0));
    if local_allocations != 0 {
        STAT_ALLOCATIONS.fetch_add(local_allocations, Ordering::Relaxed);
    }
    HEAP.with(|cell| {
        let mut local = cell.borrow_mut();
        global_heap.objects.append(&mut local.objects);
        global_heap.addresses.absorb(&mut local.addresses);
        // Slab ownership follows the objects: without this the thread-local
        // pool would deallocate slabs that still hold objects registered in
        // the shared heap.
        global_heap.pool.absorb(&mut local.pool);
        // The local heap keeps its threshold/stress configuration for a later
        // `hydro_runtime_init`; the objects now belong to the shared registry.
        local.objects.shrink_to_fit();
        local.addresses.shrink_to_fit();
    });
    SHARED.store(true, Ordering::Release);
    // The weak table moves with the objects it describes. Take the weak lock
    // only after releasing the heap lock (documented order: `WEAK` first).
    drop(global_heap);
    // Native class objects are process-wide Python types once threads share
    // the heap; publish the main thread's cached classes so every worker sees
    // the same `type(x)` identity instead of building private duplicates.
    crate::value::on_heap_shared();
    crate::modules::contextvars::on_heap_shared();
    weakrefs_enable_shared();
    // Finalizer records follow their cells into the process-wide registry:
    // the shared sweep forgets them and any thread may run their methods.
    finalizers_enable_shared();
    // `_thread` may be started from inside a fiber. The bound/aux mirroring
    // was a no-op while the heap was local; publish the current state now so
    // a shared safepoint can validate this thread's saved context.
    if let Some((low, high)) = stack_bounds() {
        with_current_gc(|gc| {
            gc.stack_low.store(low, Ordering::Release);
            gc.stack_high.store(high, Ordering::Release);
        });
    }
    let aux = [AUX_MAIN.with(Cell::get), AUX_CTX.with(Cell::get)];
    if aux != [(0, 0); 2] {
        set_aux_stack(aux[0].0, aux[0].1, aux[1].0, aux[1].1);
    }
}

/// Frees every registered object and clears the registry. Called by
/// `hydro_runtime_init` after the exception state has been reset, so no tagged
/// pending value can survive the free.
///
/// Only valid while no runtime thread is alive: `hydro_runtime_init` must run
/// once at program start, never from a spawned thread.
pub(crate) fn reset() {
    // Unit tests run concurrently in one process. A test that inspects the
    // spawn registry must not lose it to another test's `hydro_runtime_init`.
    #[cfg(test)]
    let _registry_guard = crate::spawn::TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Invalidate per-thread class caches (they compare against the
    // generation) and drop every weak reference: the heap they describe is
    // about to be freed.
    GENERATION.fetch_add(1, Ordering::Relaxed);
    weakrefs_reset();
    // A queued finalizer's instance lives in the heap that is about to be
    // freed; the records must not survive into the next program run.
    finalizers_reset();
    // The async loop owns persistent roots; drop it first, then clear every
    // registration's persistent slots. A fresh run must not inherit them.
    crate::modules::asyncio::reset();
    {
        let registry = lock_thread_registry();
        for gc in registry.values() {
            gc.permanent_roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
            gc.persistent
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
    }
    HEAP.with(|cell| cell.borrow_mut().free_all());
    // A fresh program run must not resolve functions from the previous one.
    crate::spawn::reset();
    // HNA modules cache tagged values and persistent roots in a process-wide
    // registry; the heap that backed them is gone.
    crate::native::reset();
    // The registered unittest classes lived in the freed heap; drop the
    // stale tagged values before user code runs.
    crate::modules::unittest::reset();
    // Defensive cleanup of a previous run in the same process (the runtime
    // tests reuse their process). Legal because the precondition above says
    // no thread is alive.
    if shared() {
        lock_global().free_all();
        SHARED.store(false, Ordering::Release);
    }
    MARKING.store(false, Ordering::SeqCst);
    clear_worklist();
    clear_local_worklist();
    // No fiber is running or suspended across a runtime reset, and freeing the
    // heaps above dropped every fiber payload, whose `Drop` unregistered its
    // root ranges.
    AUX_MAIN.with(|slot| slot.set((0, 0)));
    AUX_CTX.with(|slot| slot.set((0, 0)));
    ACTIVE_THREADS.store(1, Ordering::Release);
    THREAD_ID.with(|id| id.set(1));
    // Drop stale registrations from a previous run and register the main
    // thread, whose stack the local-mode collector and every shared-mode
    // collection scan.
    {
        let mut registry = lock_thread_registry();
        registry.clear();
        GC_CONDVAR.notify_all();
    }
    GC_REQUESTED.store(false, Ordering::SeqCst);
    PARKED.store(0, Ordering::SeqCst);
    GC_SELF.with(|cell| cell.borrow_mut().take());
    with_scoped_roots(|state| {
        state.active = false;
        state.roots.clear();
        state.scope = crate::value::NONE;
    });
    reset_recent_roots();
    // The previous run's shadow frames and their publication are stale: the
    // slots they describe may already be gone from this thread's stack.
    roots::clear_current();
    register_current_thread(1, Vec::new());
}

/// One collection pass over the active heap, without draining callbacks or
/// finalizers.
fn collect_pass() -> i64 {
    if shared() {
        collect_shared(None)
    } else {
        collect_with_root(None) as i64
    }
}

/// Runs one collection after an explicit generator/coroutine `close()`
/// released its frame storage.
///
/// CPython deallocates the object a cleared generator frame owned immediately,
/// which finalizes any suspended generator it held (running that generator's
/// `finally` blocks). Hydro's collector normally finalizes unreachable
/// generators during its next cycle; running a cycle here makes that happen
/// synchronously with `close()` while the closed frame has already dropped
/// its locals. Only explicit closes call this: normal generator exhaustion
/// and return never do.
///
/// Skipped while a finalizer drain is already running (the drain itself calls
/// `close_value` through `finalize_unreachable`) and when a close-triggered
/// collection is already in progress on this thread, so user code executed by
/// the collection cannot recursively collect.
pub(crate) fn collect_after_close() {
    if RUNNING_FINALIZERS.with(Cell::get) || CLOSE_COLLECTING.with(Cell::get) {
        return;
    }
    CLOSE_COLLECTING.with(|flag| flag.set(true));
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            CLOSE_COLLECTING.with(|flag| flag.set(false));
        }
    }
    let _guard = ResetGuard;
    // Closing is an explicit collection point reached from generated code:
    // live generated-frame values are precise roots, so the conservative
    // stack scan must not resurrect a dead spill word holding the generator
    // whose frame just cleared (the same rule `gc.collect()` uses).
    let _ = collect_explicit();
}

/// Forces a collection (ABI `hydro_gc_collect`). Returns the number of freed
/// objects; returns `0` when another collector is already running.
///
/// When the pass queued finalizers, they run here and then one *settling*
/// pass runs inside the same `gc.collect()` call. That mirrors CPython, which
/// finalizes and reclaims the same unreachable set in one collection:
///
/// * an acyclic receiver keeps its weak references armed for its finalizer, so
///   a resurrecting `__del__` leaves them valid (CPython's reference-count
///   deallocation semantics);
/// * a receiver that was *not* resurrected is still unreachable in the
///   settling pass, which clears its weak references and reclaims it now
///   instead of deferring both to the next `gc.collect()`;
/// * cyclic receivers already had their weak references cleared in the first
///   pass, and are reclaimed here too unless their finalizer resurrected them.
///
/// Each `__del__` still runs at most once: the tracking record outlives the
/// first pass and the settling pass never queues a finalized cell again.
pub(crate) fn collect() -> i64 {
    let mut freed = collect_pass();
    // `gc.collect()` is a safe point: no GC lock is held and no unrooted
    // allocation is in flight. Run callbacks queued by this (or an earlier)
    // collection here, the same way CPython runs them from the collector.
    run_pending_weakref_callbacks();
    if run_pending_finalizers() {
        // Finalizers ran: settle the deferred weak references and reclaim the
        // receivers that were not resurrected, in this same collection call.
        freed += collect_pass();
        run_pending_weakref_callbacks();
        // Finalizers queued by the settling pass (objects that died as a
        // consequence of the first drain) run here; they are reclaimed by the
        // next collection, like any other newly unreachable object.
        let _ = run_pending_finalizers();
    }
    freed
}

/// Root set of one registered thread, captured while it is parked.
struct RootSnapshot {
    /// Saved stack pointer (`0` for the collector's own registration, whose
    /// live stack is scanned directly).
    sp: usize,
    high: usize,
    regs: [usize; REG_WORDS],
    pending: i64,
    handled: Vec<i64>,
    /// Scoped roots (`root_values`), truncated by `release_roots`.
    roots: Vec<i64>,
    /// Permanent out-of-stack roots (`add_thread_root`).
    permanent_roots: Vec<i64>,
    /// Persistent roots of the thread registration.
    persistent: Vec<i64>,
    /// Precise frames/ranges active in this thread's context (published by
    /// the mutator at its safepoint, or read directly for the collector).
    precise: PublishedRoots,
    /// Conservative root ranges of suspended fibers owned by this thread.
    suspended: Vec<(usize, usize)>,
}

/// True when every registered thread other than the caller is parked or has
/// exited. The caller must hold the registry lock.
fn all_others_parked(registry: &HashMap<i64, Arc<ThreadGc>>) -> bool {
    let self_id = current_thread_id();
    registry.iter().all(|(&id, gc)| {
        id == self_id || gc.exited.load(Ordering::Acquire) || gc.parked.load(Ordering::Acquire)
    })
}

/// True when every live thread has a registration.
///
/// A thread that was spawned but has not reached [`register_thread`] yet is
/// invisible to the registry while it already holds tagged values in its Rust
/// closure; its stack must not be scanned, so collections are abandoned until
/// it registered (the spawner waits for that before returning, so this is a
/// very short window). `ACTIVE_THREADS` is decremented after a thread removes
/// its registration, so a stale over-count only costs one skipped collection.
fn all_threads_registered(registry: &HashMap<i64, Arc<ThreadGc>>) -> bool {
    ACTIVE_THREADS.load(Ordering::Acquire) <= registry.len()
}

/// Collects the root sets of every registered thread and validates their
/// saved contexts.
///
/// The caller must hold the registry lock and have verified
/// [`all_others_parked`]. Returns `None` when a thread's saved context cannot
/// be scanned safely; the caller then abandons the collection instead of
/// freeing possibly reachable objects.
fn snapshot_roots(registry: &HashMap<i64, Arc<ThreadGc>>) -> Option<Vec<RootSnapshot>> {
    let self_id = current_thread_id();
    // The world is stopped for the snapshot, so the global registries are
    // stable while they are copied. Published precise roots are keyed by the
    // per-OS-thread token used by the registration.
    let mut published: HashMap<u64, PublishedRoots> = roots::snapshot_all().into_iter().collect();
    // The collector's own context never parked, so its publication may be
    // older than the frames it holds right now; read the live set instead.
    let self_precise = roots::snapshot_current();
    let mut snapshots = Vec::with_capacity(registry.len());
    for (&id, gc) in registry.iter() {
        let pending = gc.pending.load(Ordering::Acquire);
        // Roots are installed before the thread is inserted into the registry
        // and only cleared after it marked itself exited, so copying them
        // under the registry lock is safe.
        let roots = if id == self_id {
            with_scoped_roots(|state| {
                if state.active {
                    let mut roots = state.roots.to_vec();
                    // Only a collection started by an allocation can interrupt
                    // a native owner holding fresh values in a Rust Vec; an
                    // explicit `gc.collect()` must not be kept from freeing
                    // garbage by the recent-allocation ring.
                    if IN_ALLOC_COLLECT.with(std::cell::Cell::get) {
                        extend_recent_roots(&mut roots);
                    }
                    roots
                } else {
                    Vec::new()
                }
            })
        } else {
            gc.roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        let permanent_roots = gc
            .permanent_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let handled = gc
            .handled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let persistent = gc
            .persistent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let precise = if id == self_id {
            self_precise.clone()
        } else {
            // A parked thread published just before parking; a missing entry
            // means it never used precise roots.
            published.remove(&gc.token).unwrap_or_default()
        };
        let mut suspended: Vec<(usize, usize)> = Vec::new();
        let aux = [
            (
                gc.aux_low.load(Ordering::Acquire),
                gc.aux_high.load(Ordering::Acquire),
            ),
            (
                gc.aux2_low.load(Ordering::Acquire),
                gc.aux2_high.load(Ordering::Acquire),
            ),
        ];
        for (low, high) in aux {
            if high > low {
                suspended.push((low, high));
            }
        }
        if id == self_id {
            // The caller's live stack/registers are scanned directly; only
            // its pending mirror, roots and suspended fiber ranges contribute
            // separately.
            snapshots.push(RootSnapshot {
                sp: 0,
                high: 0,
                regs: [0; REG_WORDS],
                pending,
                handled,
                roots,
                permanent_roots,
                persistent,
                precise,
                suspended,
            });
            continue;
        }
        if gc.exited.load(Ordering::Acquire) {
            continue;
        }
        if !gc.parked.load(Ordering::Acquire) {
            return None;
        }
        let sp = gc.saved_sp.load(Ordering::Acquire);
        let high = gc.stack_high.load(Ordering::Acquire);
        let low = gc.stack_low.load(Ordering::Acquire);
        if sp == 0 || high == 0 || low == 0 || sp < low || sp > high {
            return None;
        }
        let regs = *gc.saved_regs.lock().unwrap_or_else(|e| e.into_inner());
        snapshots.push(RootSnapshot {
            sp,
            high,
            regs,
            pending,
            handled,
            roots,
            permanent_roots,
            persistent,
            precise,
            suspended,
        });
    }
    Some(snapshots)
}

/// Appends the byte extents covered by precise root descriptors.
fn push_root_extents(
    frames: &[roots::RootFrame],
    ranges: &[roots::RootRange],
    extents: &mut Vec<(usize, usize)>,
) {
    for frame in frames {
        if frame.high > frame.low {
            extents.push((frame.low, frame.high));
        }
    }
    for range in ranges {
        let low = range.base as usize;
        let high = low.saturating_add(range.count.saturating_mul(8));
        if high > low {
            extents.push((low, high));
        }
    }
}

/// Adds one root set's precise slot arrays, scope ranges and generated-frame
/// extents to `extents`.
fn push_precise_extents(precise: &PublishedRoots, extents: &mut Vec<(usize, usize)>) {
    for frame in precise.frames() {
        if frame.high > frame.low {
            extents.push((frame.low, frame.high));
        }
        if frame.sp != 0 && frame.stack_high > frame.sp {
            extents.push((frame.sp, frame.stack_high));
        }
    }
    for range in precise.ranges() {
        let low = range.base as usize;
        let high = low.saturating_add(range.count.saturating_mul(8));
        if high > low {
            extents.push((low, high));
        }
    }
}

/// Appends the precise root extents of every registered fiber in `objects`.
///
/// A suspended fiber's live frame slots sit on its private stack, and
/// `FiberState::trace` marks exactly those slots through `saved_roots` once
/// the fiber object itself is reachable. The stack is also scanned
/// conservatively as a lifetime root range, so mixed-mode scans must skip the
/// precise extents here too: otherwise a slot that holds the generator itself
/// (a `gen.send(gen)` refcycle) would mark the fiber from its own stack, and it
/// could never become white for finalization.
fn push_fiber_root_extents(objects: &[*mut HydroObj], extents: &mut Vec<(usize, usize)>) {
    for &obj in objects {
        // SAFETY: every registry pointer is live, and this runs either on the
        // single owning thread (local mode) or with the world stopped before
        // any cell is released (shared mode).
        if let ObjDataRef::Fiber(fiber) = unsafe { (*obj).data_ref() } {
            push_root_extents(
                fiber.saved_roots.frames(),
                fiber.saved_roots.ranges(),
                extents,
            );
            let mut generated = Vec::new();
            fiber.saved_frames.append_roots(&mut generated);
            push_root_extents(&generated, &[], extents);
        }
    }
}

/// Sorts and merges overlapping or adjacent byte extents, so a conservative
/// scan can skip them with a single monotonic cursor.
fn merge_extents(mut extents: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    extents.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(extents.len());
    for (low, high) in extents {
        match merged.last_mut() {
            Some(last) if low <= last.1 => last.1 = last.1.max(high),
            _ => merged.push((low, high)),
        }
    }
    merged
}

/// Byte extents of the precise frames/ranges in `snapshots` plus the extras
/// gathered by the caller, sorted and merged.
///
/// Conservative stack scans skip these bytes: the precise slots are marked
/// exactly, so scanning their raw words again would only resurrect stale
/// values that the precise shadow stack has already forgotten (a slot reused
/// for a dead temporary). Generated frames contribute their `sp..stack_high`
/// extent (their spills are exclusively precise), and suspended fibers
/// contribute their saved root extents as extras (see
/// [`push_fiber_root_extents`]). Merging makes the exclusion check a single
/// linear pass alongside the scan cursor.
fn precise_exclusions(snapshots: &[RootSnapshot], extra: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut extents: Vec<(usize, usize)> = Vec::new();
    for snapshot in snapshots {
        push_precise_extents(&snapshot.precise, &mut extents);
    }
    extents.extend_from_slice(extra);
    merge_extents(extents)
}

/// Marks every root of a snapshot set plus the caller's live stack,
/// registers and pending exception.
///
/// Precise frames/ranges are always marked slot by slot through
/// [`mark_word`], so a stale tagged value can only be ignored (the address
/// index validates it), never dereferenced. In strict mode (`strict`) no
/// conservative stack/register scan runs at all; in mixed mode those scans
/// skip the byte extents of the precise slots and the saved roots of suspended
/// fibers (`fiber_extents`).
fn mark_roots(
    snapshots: &[RootSnapshot],
    extra_root: Option<i64>,
    addresses: &AddressSet,
    self_sp: usize,
    self_high: usize,
    strict: bool,
    fiber_extents: &[(usize, usize)],
) {
    let precise_on = precise_enabled();
    let exclusions = if precise_on && !strict {
        precise_exclusions(snapshots, fiber_extents)
    } else {
        Vec::new()
    };
    if let Some(root) = extra_root {
        mark_word(root as usize, addresses);
    }
    // The caller's own pending exception, handler stack and live context.
    mark_word(exc::pending_value() as usize, addresses);
    for value in exc::handled_values() {
        mark_word(value as usize, addresses);
    }
    if !strict {
        scan_stack_excluding(self_sp, self_high, addresses, &exclusions);
        mark_captured_registers(addresses);
    }

    // Parked threads' precise roots, pending mirrors, handler stacks,
    // out-of-stack roots (spawn arguments held only by Rust closures),
    // persistent roots and saved stacks/registers.
    let mut precise_frames = 0u64;
    for thread in snapshots {
        precise_frames += thread.precise.frames().len() as u64;
        if precise_on {
            thread
                .precise
                .mark(|value| mark_word(value as usize, addresses));
        }
        mark_word(thread.pending as usize, addresses);
        for &value in &thread.handled {
            mark_word(value as usize, addresses);
        }
        for &root in &thread.roots {
            mark_word(root as usize, addresses);
        }
        for &root in &thread.permanent_roots {
            mark_word(root as usize, addresses);
        }
        for &root in &thread.persistent {
            mark_word(root as usize, addresses);
        }
        if strict {
            continue;
        }
        if thread.high > thread.sp {
            scan_stack_excluding(thread.sp, thread.high, addresses, &exclusions);
        }
        for &register in &thread.regs {
            mark_word(register, addresses);
        }
        for &(low, high) in &thread.suspended {
            if high > low {
                // The auxiliary ranges published by a fiber resume (the
                // resumer's native stack). A range containing this thread's
                // live stack pointer is the stack it is running on: the part
                // below `sp` is returned frames whose stale slots must not
                // retain objects. The self snapshot carries no saved `sp`; its
                // live one is `self_sp`.
                let bottom = if thread.sp == 0 { self_sp } else { thread.sp };
                let low = if low < bottom && bottom < high {
                    bottom
                } else {
                    low
                };
                scan_stack_excluding(low, high, addresses, &exclusions);
            }
        }
    }
    if !strict {
        // Every live fiber root range in the process, filtered by each fiber's
        // current phase: a suspended fiber's stack/event registers and a
        // running fiber's saved resumer registers. The world is stopped, so
        // the registry and the fiber state are stable.
        scan_fiber_root_ranges(self_sp, addresses, &exclusions, None);
    }
    // Rust-side values owned by thread-independent runtime state (module
    // globals, attribute overrides, cached module views). No thread
    // registration owns them, so thread exit cannot drop these roots.
    mark_global_roots(addresses);
    // References pinned by an in-progress `getweakrefs` are keeping their
    // result objects reachable from outside the scanned stacks.
    mark_weak_pins(addresses);
    // Instances whose `__del__` is queued or running are kept reachable so
    // the method can run on an intact object.
    mark_finalizer_pins(addresses);
    STAT_PRECISE_FRAMES.store(precise_frames, Ordering::Relaxed);
}

/// Abandons a collection: resets every colour, drops the worklist and
/// releases the world. The caller must hold the registry lock.
///
/// Leaking is always preferable to freeing a reachable object; the next
/// collection retries from a clean, all-white heap.
fn abort_shared_collection() -> i64 {
    {
        let heap = lock_global();
        for &obj in &heap.objects {
            // SAFETY: every registered pointer is live.
            unsafe { (*(obj)).marked.store(WHITE, Ordering::Release) };
        }
        // Cleared under the heap lock for the same reason as in the sweep:
        // no allocation may observe `MARKING` after the heap lock is
        // released without also being seen by the next collection.
        MARKING.store(false, Ordering::SeqCst);
        WEAK_FROZEN.store(false, Ordering::SeqCst);
        WEAK_PARTITIONED.store(false, Ordering::SeqCst);
    }
    clear_worklist();
    GC_REQUESTED.store(false, Ordering::SeqCst);
    GC_CONDVAR.notify_all();
    0
}

/// Reads `HYDRO_GC_STATS` once per collection; stats are off by default.
fn gc_stats_enabled() -> bool {
    std::env::var("HYDRO_GC_STATS")
        .map(|value| value.trim() == "1")
        .unwrap_or(false)
}

/// Runs an incremental concurrent mark-&-sweep in shared mode.
///
/// Only two short windows stop the world (root snapshot and final rescan);
/// marking and the dropping of white payloads run while the other threads
/// keep mutating. Returns `0` without collecting when another collector is
/// already running, or when a thread context cannot be scanned safely. The
/// caller must not hold the heap mutex.
fn collect_shared(extra_root: Option<i64>) -> i64 {
    if holds_graph_lock() {
        return 0;
    }
    let Ok(_collector) = GC_LOCK.try_lock() else {
        return 0;
    };

    // The caller's own stack must be bounded before anything is marked;
    // leaking is always preferable to freeing a reachable object.
    let marker: usize = 0;
    let self_sp = &marker as *const usize as usize;
    let Some((self_low, self_high)) = stack_bounds() else {
        return 0;
    };
    if self_sp < self_low || self_sp >= self_high {
        return 0;
    }

    let stats = gc_stats_enabled();
    // Strict precise mode disables every conservative stack/register scan;
    // mixed mode keeps them but excludes the precise slot extents.
    let strict = strict_scans();
    let started = Instant::now();

    // A successful collection leaves the worklist empty and an aborted one
    // clears it; start from a known state anyway.
    clear_worklist();
    // From now on allocations are born grey and inserted edges mark their
    // child when the parent is already black, so the mutators may run while
    // the worklist drains.
    MARKING.store(true, Ordering::SeqCst);
    WEAK_PARTITIONED.store(false, Ordering::SeqCst);

    // ---- Stage A: root snapshot (stop the world) ----
    let mut registry = lock_thread_registry();
    GC_REQUESTED.store(true, Ordering::SeqCst);
    GC_CONDVAR.notify_all();
    while !all_others_parked(&registry) {
        registry = GC_CONDVAR.wait(registry).unwrap_or_else(|e| e.into_inner());
    }
    // A thread that has not registered yet is invisible to the scan and may
    // hold the only reference to an object; abandon rather than risk it.
    if !all_threads_registered(&registry) {
        return abort_shared_collection();
    }
    let (addresses, fiber_extents) = {
        // All other threads are parked: the registry and address index are
        // stable while they are copied. Suspended fibers' precise slots are
        // excluded from the conservative scan of their private stacks, so a
        // self-referential generator is not kept alive by its own frame.
        let heap = lock_global();
        let mut fiber_extents = Vec::new();
        if !strict && precise_enabled() {
            push_fiber_root_extents(&heap.objects, &mut fiber_extents);
        }
        (heap.addresses.clone(), fiber_extents)
    };
    let Some(snapshots) = snapshot_roots(&registry) else {
        return abort_shared_collection();
    };
    mark_roots(
        &snapshots,
        extra_root,
        &addresses,
        self_sp,
        self_high,
        strict,
        &fiber_extents,
    );
    drop(snapshots);
    drop(addresses);
    drop(fiber_extents);
    // Release the world: the mutators run while the worklist drains.
    GC_REQUESTED.store(false, Ordering::SeqCst);
    GC_CONDVAR.notify_all();
    drop(registry);
    let pause_a = started.elapsed();

    // ---- Stage B: concurrent marking ----
    let mark_start = Instant::now();
    drain_worklist();
    let mark_time = mark_start.elapsed();

    // ---- Stage C: final rescan (stop the world) ----
    let pause_start = Instant::now();
    let mut registry = lock_thread_registry();
    GC_REQUESTED.store(true, Ordering::SeqCst);
    GC_CONDVAR.notify_all();
    while !all_others_parked(&registry) {
        registry = GC_CONDVAR.wait(registry).unwrap_or_else(|e| e.into_inner());
    }
    if !all_threads_registered(&registry) {
        return abort_shared_collection();
    }
    // The registry lock stays held across rescan and drain: no thread can
    // register, allocate or publish a barrier once every other thread is
    // parked, so the final drain is complete.
    let (addresses, fiber_extents) = {
        let heap = lock_global();
        let mut fiber_extents = Vec::new();
        if !strict && precise_enabled() {
            push_fiber_root_extents(&heap.objects, &mut fiber_extents);
        }
        (heap.addresses.clone(), fiber_extents)
    };
    let Some(snapshots) = snapshot_roots(&registry) else {
        return abort_shared_collection();
    };
    mark_roots(
        &snapshots,
        extra_root,
        &addresses,
        self_sp,
        self_high,
        strict,
        &fiber_extents,
    );
    drop(snapshots);
    drop(fiber_extents);
    drain_worklist();
    // Defensive: no grey object should survive the final drain. If one does
    // (a barrier/allocation that raced a phase transition), re-queue it now
    // and trace it; the world is stopped, so this both terminates and avoids
    // sweeping a parent whose children are still white.
    loop {
        let mut found = false;
        {
            let heap = lock_global();
            for &obj in &heap.objects {
                // SAFETY: every registered pointer is live.
                if unsafe { (*obj).marked.load(Ordering::Acquire) } == GREY {
                    push_work(obj as usize);
                    found = true;
                }
            }
        }
        if !found {
            break;
        }
        drain_worklist();
    }
    // Unreachable instances whose class defines `__del__`, and unreachable
    // generators whose body still owes `finally` blocks, must not be
    // partitioned away: resurrect them and queue their finalizer now, while
    // the world is stopped and no cell is released, so it can run on an
    // intact object after the cycle. The rescan index classifies each
    // candidate's white subgraph as cyclic or acyclic. The registry lock is
    // still held, so the live-thread set needed to decide whether a generator
    // can still be resumed is read here.
    let live_tokens: HashSet<u64> = registry
        .values()
        .filter(|gc| !gc.exited.load(Ordering::Acquire))
        .map(|gc| gc.token)
        .collect();
    resurrect_shared_finalizers(&addresses, &live_tokens);
    drain_worklist();
    // The world is still stopped and no white cell has been released. Freeze
    // the weak table now: references whose object lost the rescan disappear,
    // targets that lost it are cleared, and every target that remains is
    // guaranteed to survive this cycle. Cyclic finalizer candidates had their
    // references cleared; an acyclic candidate keeps them until its finalizer
    // has run (see `FinalizerRecord::clear_weak`).
    clear_weakrefs_shared();
    drop(addresses);
    // Release the world for the sweep. `MARKING` stays set, so allocations
    // made now are born grey and queued; they are live by construction and
    // the partition below keeps them.
    GC_REQUESTED.store(false, Ordering::SeqCst);
    GC_CONDVAR.notify_all();
    drop(registry);
    let pause = pause_a + pause_start.elapsed();

    // ---- Stage D: concurrent sweep ----
    let sweep_start = Instant::now();
    // The only heap-lock section of the sweep: partition the registry. The
    // white objects leave it, survivors are reset to white and the address
    // index is rebuilt. Nothing is dropped under the lock.
    let whites = {
        let mut heap = lock_global();
        let whites = partition_whites(&mut heap);
        heap.last_collection_objects = heap.objects.len();
        // Keep the stack baseline at the collection peak while the white
        // payloads are dropped so allocations during the drop do not keep
        // retrying a collection this collector already owns.
        heap.last_collection_external_bytes = super::external::bytes();
        heap.refresh_object_limit();
        heap.refresh_external_limit();
        // Colours are no longer a liveness signal from here on.
        WEAK_PARTITIONED.store(true, Ordering::SeqCst);
        whites
    };
    let freed = whites.len();
    // Drop payloads outside every lock, with the mutators running: no Hydro
    // object can reference these addresses any more (the final rescan and
    // insertion barriers published every live edge before the world was
    // released), so the payloads can be dropped concurrently with allocation
    // and mutation. The cells themselves are returned to the pool in stage E,
    // which already takes the heap lock briefly for the colour reset.
    for &obj in &whites {
        // SAFETY: every pointer came from `ObjectPool::allocate` in
        // `register_box`, was removed from the registry while the heap lock
        // was held and is owned by this collector, so its payload is dropped
        // exactly once here.
        unsafe { ObjectPool::drop_object(obj) };
    }

    // ---- Stage E: reset colours and finish ----
    let pool_stats = {
        // A mutator that acquires the heap lock after this must observe
        // `MARKING == false`, so no grey object can be created for a finished
        // cycle. The reset also whitens the grey objects allocated during the
        // sweep (they are live and registered).
        let mut heap = lock_global();
        for &obj in &heap.objects {
            // SAFETY: every registered pointer is live.
            unsafe { (*obj).marked.store(WHITE, Ordering::Release) };
        }
        // A tracked finalizer record must not outlive its cell: the pool hands
        // the address to a later allocation, which must be finalizable again.
        forget_finalized_shared(&whites);
        for &obj in &whites {
            // SAFETY: the payload was dropped above; the cell becomes
            // available for reuse and must not be dereferenced afterwards.
            heap.pool.reclaim(obj);
        }
        // The white fiber stacks were only released when the payloads were
        // dropped above, so record the true live baseline here rather than
        // while the doomed stacks still counted toward `live_stack_bytes`.
        heap.last_collection_external_bytes = super::external::bytes();
        heap.refresh_external_limit();
        MARKING.store(false, Ordering::SeqCst);
        WEAK_FROZEN.store(false, Ordering::SeqCst);
        WEAK_PARTITIONED.store(false, Ordering::SeqCst);
        heap.pool.stats()
    };
    drop(whites);
    // Outside the heap lock: a barrier that pushed between the reset and this
    // clear leaves a harmless stale entry (the next collection starts by
    // clearing the worklist and the object is live and white).
    clear_worklist();
    drop(_collector);

    let sweep_time = sweep_start.elapsed();
    record_collection(pause, mark_time, sweep_time, freed);

    // Adaptive threshold: the whole cycle is the collection's cost in shared
    // mode. The update needs the heap lock but nothing else: the collector
    // lock was released above and no other GC lock is held.
    let (threshold, adaptive, samples) = {
        let total_us = micros(started.elapsed());
        let mut heap = lock_global();
        heap.record_collection_timing(total_us, Instant::now());
        (heap.threshold, heap.adaptive, heap.adaptive_samples)
    };

    if stats {
        eprintln!(
            "hydro-gc: pause_ms={:.3} mark_ms={:.3} sweep_ms={:.3} freed={} \
             slabs={} capacity={} live={} reused={} threshold={} adaptive={} \
             samples={} precise={} precise_frames={}",
            pause.as_secs_f64() * 1000.0,
            mark_time.as_secs_f64() * 1000.0,
            sweep_time.as_secs_f64() * 1000.0,
            freed,
            pool_stats.slabs,
            pool_stats.capacity,
            pool_stats.live,
            pool_stats.reused,
            threshold,
            adaptive,
            samples,
            if strict { "strict" } else { "mixed" },
            STAT_PRECISE_FRAMES.load(Ordering::Relaxed)
        );
    }
    freed as i64
}

/// Assigns and returns this OS thread's Python-visible id. The first thread
/// to ask is the main thread (id 1); spawned threads get their id from
/// [`new_thread_id`] and install it with [`register_thread`] before running
/// user code.
pub(crate) fn current_thread_id() -> i64 {
    THREAD_ID.with(|cell| {
        let mut id = cell.get();
        if id == 0 {
            id = 1;
            cell.set(id);
        }
        id
    })
}

/// Allocates an id for a new thread. Id 1 is reserved for the main thread.
pub(crate) fn new_thread_id() -> i64 {
    NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed)
}

/// Installs the calling thread's id at the start of a spawned thread and
/// registers it for stop-the-world collection (stack bounds, context,
/// pending mirror, thread roots) before any user code runs.
///
/// `roots` are tagged values the newly spawned thread owns outside its stack
/// (the `_thread.start_new_thread` callable and arguments, which live in the
/// Rust closure until the generated code receives them). They are installed
/// together with the registration, so a collector that can see the thread in
/// the registry already sees its roots and may free neither.
pub(crate) fn register_thread(id: i64, roots: Vec<i64>) {
    THREAD_ID.with(|cell| cell.set(id));
    register_current_thread(id, roots);
}

/// Creates the registration of the calling thread and inserts it into the
/// process-wide table. Called by [`reset`] for the main thread and by
/// [`register_thread`] for spawned threads.
fn register_current_thread(id: i64, roots: Vec<i64>) {
    let (low, high) = native_stack_bounds().unwrap_or((0, 0));
    let gc = Arc::new(ThreadGc {
        id,
        token: current_gc_token(),
        stack_low: AtomicUsize::new(low),
        stack_high: AtomicUsize::new(high),
        aux_low: AtomicUsize::new(0),
        aux_high: AtomicUsize::new(0),
        aux2_low: AtomicUsize::new(0),
        aux2_high: AtomicUsize::new(0),
        parked: AtomicBool::new(false),
        exited: AtomicBool::new(false),
        saved_sp: AtomicUsize::new(0),
        saved_regs: Mutex::new([0; REG_WORDS]),
        pending: AtomicI64::new(crate::value::NONE),
        handled: Mutex::new(Vec::new()),
        roots: Mutex::new(Vec::new()),
        // The spawn arguments are installed before the registration becomes
        // visible, so a collector already sees them. They are permanent (not
        // scoped) so no `release_roots` marker on the new thread can drop them.
        permanent_roots: Mutex::new(roots),
        persistent: Mutex::new(Vec::new()),
    });
    GC_SELF.with(|cell| *cell.borrow_mut() = Some(gc.clone()));
    with_scoped_roots(|state| {
        state.active = true;
        state.roots.clear();
        state.scope = crate::value::NONE;
    });
    reset_recent_roots();
    let mut registry = lock_thread_registry();
    registry.insert(id, gc);
    GC_CONDVAR.notify_all();
}

/// Records a new live thread. Called before the OS thread is spawned so the
/// collector already sees the upcoming thread.
pub(crate) fn enter_thread() {
    ACTIVE_THREADS.fetch_add(1, Ordering::AcqRel);
}

/// Undoes [`enter_thread`] when the OS thread could not be spawned. The
/// calling thread keeps its own registration; only the live-thread count is
/// rolled back.
pub(crate) fn leave_unstarted_thread() {
    ACTIVE_THREADS.fetch_sub(1, Ordering::AcqRel);
}

/// Records that a spawned thread has exited: marks it exited, removes it from
/// the collector registry and wakes a waiting collector.
pub(crate) fn leave_thread() {
    // Run callbacks and finalizers queued for this thread while its
    // registration and stack are still intact. Skip while a collector is
    // stopping the world: the pins keep the references alive until the next
    // drain or reset.
    if !GC_REQUESTED.load(Ordering::SeqCst) && !MARKING.load(Ordering::Acquire) {
        run_pending_weakref_callbacks();
        let _ = run_pending_finalizers();
    }
    let token = current_gc_token();
    if let Some(gc) = GC_SELF.with(|cell| cell.borrow_mut().take()) {
        gc.exited.store(true, Ordering::SeqCst);
        let mut registry = lock_thread_registry();
        registry.remove(&gc.id);
        GC_CONDVAR.notify_all();
        // Drop the registry lock before the roots lock, matching the
        // collector's registry-then-roots order. The spawn arguments (tagged
        // values owned by the thread's Rust closure), the permanent
        // out-of-stack roots and the persistent roots are released here.
        drop(registry);
        crate::modules::threading::forget_thread(gc.id);
        gc.roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        gc.permanent_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        gc.persistent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
    with_scoped_roots(|state| {
        state.active = false;
        *state.roots = Vec::new();
        state.scope = crate::value::NONE;
    });
    reset_recent_roots();
    // The private heap dies with the thread: its queued finalizers can never
    // run now, and their records must not block finalization of a future
    // object that reuses the address.
    finalizers_forget_thread(token);
    // No shadow frame survives the thread that owns its slots: drop the
    // active set and the published snapshot so the collector can never see
    // (and dereference) a dangling slot array.
    roots::clear_current();
    ACTIVE_THREADS.fetch_sub(1, Ordering::AcqRel);
}

/// Number of live runtime threads, including the main thread.
pub(crate) fn active_threads() -> usize {
    ACTIVE_THREADS.load(Ordering::Acquire)
}

/// The ids of every registered live thread, sorted ascending.
///
/// `threading.enumerate()` maps these to its identity-stable `Thread` objects.
/// A thread is removed from the registry by [`leave_thread`] before it exits,
/// so the list never names a dead worker.
pub(crate) fn thread_ids() -> Vec<i64> {
    let registry = lock_thread_registry();
    let mut ids: Vec<i64> = registry.keys().copied().collect();
    ids.sort_unstable();
    ids
}

/// Resets the collector and thread registry in a freshly forked child.
///
/// `fork` only duplicates the calling thread, so every registration of a
/// vanished thread is stale. The child becomes the main thread (id 1), the
/// live-thread count restarts at 1, and any in-flight stop-the-world request
/// is cleared. The heap contents survive the fork and stay shared; only the
/// bookkeeping is rebuilt.
///
/// Fork boundary: a lock (or any other mutex) held by a thread that vanished
/// in the fork stays locked in the child, and a queue whose waiting thread
/// vanished never wakes. Callers must fork from a stable state.
pub(crate) fn after_fork_child() {
    THREAD_ID.with(|id| id.set(1));
    GC_SELF.with(|cell| cell.borrow_mut().take());
    with_scoped_roots(|state| {
        state.active = false;
        state.roots.clear();
        state.scope = crate::value::NONE;
    });
    reset_recent_roots();
    {
        let mut registry = lock_thread_registry();
        // Every other registration belonged to a thread that does not exist
        // in the child. Its published precise roots and persistent roots must
        // not be scanned against the child's address space.
        for gc in registry.values() {
            roots::clear_thread(gc.token);
        }
        registry.clear();
    }
    ACTIVE_THREADS.store(1, Ordering::Release);
    NEXT_THREAD_ID.store(2, Ordering::Release);
    // A child inherits neither the collector nor its mark state: drop any
    // in-flight marking request, the worklist and every colour.
    MARKING.store(false, Ordering::SeqCst);
    WEAK_FROZEN.store(false, Ordering::SeqCst);
    WEAK_PARTITIONED.store(false, Ordering::SeqCst);
    clear_worklist();
    clear_local_worklist();
    // Fiber root ranges are state-driven and need no re-tagging. A generator
    // whose driving thread vanished keeps that token, so the next collection
    // abandons it (a child must not resume a fiber whose saved context belongs
    // to a thread that does not exist).
    let token = current_gc_token();
    // A `__del__` finalizer queued by a thread that vanished in the fork would
    // never run on its vanished owner; the child's only thread adopts those
    // (shared-heap instances; a private heap of a vanished thread is gone). A
    // queued generator finalizer is dropped instead: its fiber can only be
    // resumed by the vanished thread.
    {
        let mut finalizers = lock_finalizers();
        let before = finalizers.pending.len();
        finalizers.pending.retain(|item| !item.fiber);
        let removed = before - finalizers.pending.len();
        if removed > 0 {
            PENDING_FINALIZERS.fetch_sub(removed, Ordering::AcqRel);
        }
        for item in &mut finalizers.pending {
            item.owner = token;
        }
    }
    AUX_MAIN.with(|slot| slot.set((0, 0)));
    AUX_CTX.with(|slot| slot.set((0, 0)));
    reset_colors();
    GC_REQUESTED.store(false, Ordering::SeqCst);
    PARKED.store(0, Ordering::SeqCst);
    GC_CONDVAR.notify_all();
    register_current_thread(1, Vec::new());
}

/// Turns every registered object white (shared and thread-local registry).
///
/// Used by [`after_fork_child`], where a vanished collector may have left
/// grey/black objects behind that would otherwise never be swept.
fn reset_colors() {
    {
        let heap = lock_global();
        for &obj in &heap.objects {
            // SAFETY: every registered pointer is live.
            unsafe { (*(obj)).marked.store(WHITE, Ordering::Release) };
        }
    }
    HEAP.with(|cell| {
        let heap = cell.borrow();
        for &obj in &heap.objects {
            // SAFETY: every registered pointer is live.
            unsafe { (*(obj)).marked.store(WHITE, Ordering::Release) };
        }
    });
}

/// Marks from all roots and sweeps unmarked objects of the thread-local heap.
fn collect_with_root(extra_root: Option<i64>) -> usize {
    HEAP.with(|cell| {
        let mut heap = cell.borrow_mut();
        collect_state(&mut heap, extra_root)
    })
}

/// Marks from all roots and sweeps unmarked objects of the thread-local
/// heap. Returns the freed count.
///
/// Local mode has exactly one thread, so no barrier, graph-lock contention or
/// stop-the-world coordination is involved: roots are marked grey, the
/// worklist is drained and white objects are swept.
///
/// If the native stack bounds cannot be determined, or the current stack
/// pointer is outside them, the collection is skipped: leaking is always
/// preferable to freeing a reachable object.
fn collect_state(heap: &mut HeapState, extra_root: Option<i64>) -> usize {
    let marker: usize = 0;
    let sp = &marker as *const usize as usize;

    let Some((stack_low, stack_high)) = stack_bounds() else {
        return 0;
    };
    if sp < stack_low || sp >= stack_high {
        return 0;
    }

    let started = Instant::now();
    clear_local_worklist();
    let mark_start = Instant::now();
    // This collector runs on the mutator thread, so its precise roots are
    // read directly (no publication needed).
    let precise = roots::snapshot_current();
    let precise_on = precise_enabled();
    let strict = strict_scans();
    let exclusions = if !precise_on || strict {
        Vec::new()
    } else {
        let mut extents: Vec<(usize, usize)> = Vec::new();
        push_precise_extents(&precise, &mut extents);
        // Suspended fibers' precise slots live on their private stacks, which
        // are scanned conservatively; skip those bytes so a generator's own
        // frame cannot keep the generator alive (a refcycle).
        push_fiber_root_extents(&heap.objects, &mut extents);
        merge_extents(extents)
    };
    {
        let addresses = &heap.addresses;

        if let Some(root) = extra_root {
            mark_word(root as usize, addresses);
        }
        // The pending exception is a thread-local root.
        mark_word(exc::pending_value() as usize, addresses);
        // Precise frames/ranges of the frames currently on this stack.
        if precise_on {
            precise.mark(|value| mark_word(value as usize, addresses));
            STAT_PRECISE_FRAMES.store(precise.frames().len() as u64, Ordering::Relaxed);
        }
        // Rust-side owners registered through `add_thread_root` (the unittest
        // class registry, the `type()` class caches) and persistent roots are
        // invisible to the stack scan in local mode too. Scoped roots use a
        // separate vector so a stale `release_roots` marker cannot reach the
        // permanent ones.
        if let Some(gc) = current_gc() {
            with_scoped_roots(|state| {
                if state.active {
                    for &root in state.roots.iter() {
                        mark_word(root as usize, addresses);
                    }
                    if IN_ALLOC_COLLECT.with(std::cell::Cell::get) {
                        let mut recent = Vec::with_capacity(RECENT_ROOTS);
                        extend_recent_roots(&mut recent);
                        for &word in recent.iter() {
                            mark_word(word as usize, addresses);
                        }
                    }
                }
            });
            let permanent = gc
                .permanent_roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for &root in permanent.iter() {
                mark_word(root as usize, addresses);
            }
            let handled = gc
                .handled
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for &value in handled.iter() {
                mark_word(value as usize, addresses);
            }
            let persistent = gc
                .persistent
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for &root in persistent.iter() {
                mark_word(root as usize, addresses);
            }
        }
        // Module globals and their module-attribute shadows live outside any
        // thread registration, so they are marked separately in local mode.
        mark_global_roots(addresses);

        if !strict {
            scan_stack_excluding(sp, stack_high, addresses, &exclusions);
            mark_captured_registers(addresses);
            scan_aux_stack(addresses, &exclusions);
            scan_suspended_stacks(sp, addresses, &exclusions);
        }
    }
    // `getweakrefs` pins the references it is about to return; keep them and
    // their (native-only) children while the result list is being built.
    mark_weak_pins(&heap.addresses);
    // A queued or in-flight finalizer keeps its receiver (and everything
    // `__del__` reads) alive even though the program can no longer reach it.
    mark_finalizer_pins(&heap.addresses);
    drain_worklist();

    // ---- sweep -----------------------------------------------------
    // An unreachable instance whose class defines `__del__` is resurrected and
    // its finalizer queued: `run_pending_finalizers` calls it once this
    // collection is over, and the settling pass in `collect()` reclaims the
    // object if it is still dead then. Resurrecting first lets the weak pass
    // see the receiver's colour and distinguish cyclic garbage (whose weak
    // references are cleared now) from an acyclic receiver (whose references
    // stay armed until the finalizer has run).
    resurrect_local_finalizers(heap);
    drain_worklist();
    // Clear weak targets that did not survive and drop entries whose
    // reference object did not survive, before any white cell is released.
    // References with an armed callback are resurrected so the callback can
    // receive them after the collection. Cyclic finalizer candidates are
    // force-cleared; acyclic ones are grey and keep their references.
    for addr in clear_weakrefs_local(heap) {
        mark_grey(addr);
    }
    drain_worklist();
    let mark_time = mark_start.elapsed();
    let sweep_start = Instant::now();
    let freed = sweep(heap);
    crate::value::bump_class_epoch();
    let sweep_time = sweep_start.elapsed();
    heap.last_collection_objects = heap.objects.len();
    heap.last_collection_external_bytes = super::external::bytes();
    heap.refresh_object_limit();
    heap.refresh_external_limit();
    // Local mode has no separate stop-the-world window: the whole collection
    // runs with the only thread stopped, so `pause` is the total time.
    let finished = Instant::now();
    let total = finished.saturating_duration_since(started);
    record_collection(total, mark_time, sweep_time, freed);
    heap.record_collection_timing(micros(total), finished);
    freed
}

/// Whether a registry allocation is grossly oversized and worth giving back.
///
/// Collections are normally followed by roughly the same number of
/// allocations, so the surviving allocation is reused and returning it would
/// only cost a reallocation later. Only a collapsed live set (or a full
/// `free_all`) leaves a capacity this far above the current length.
fn capacity_is_oversized(capacity: usize, len: usize) -> bool {
    capacity > len.saturating_mul(4).max(1024)
}

/// Frees all white registered objects and keeps the address index in sync.
///
/// Only used by a single-threaded (local-heap) collection, where the sweep can
/// release each cell into the pool in place. The shared collector partitions
/// first and drops payloads outside the heap lock (see [`partition_whites`]).
///
/// Grey objects are kept as well (defensively: with the worklist drained they
/// should not exist) and turned white together with the black ones, so the
/// next collection starts from a clean heap.
///
/// The address index is rebuilt in place after the sweep: its allocation is
/// cleared and refilled from the surviving registry, so the cost is linear in
/// the live set instead of a hash removal per freed cell. Both registries keep
/// their allocation unless it is grossly oversized relative to the live set.
fn sweep(heap: &mut HeapState) -> usize {
    let mut freed = 0usize;
    let HeapState {
        objects,
        addresses,
        pool,
        threshold,
        ..
    } = heap;
    // Room for the allocations up to the next collection: without it every
    // cycle regrew (and rehashed) both registries from the survivors.
    let headroom = (*threshold).min(1 << 20);
    objects.retain(|&obj| {
        // SAFETY: `obj` is a live registered object. White objects are
        // unreachable and released exactly once; every surviving colour
        // is reset to white.
        let color = unsafe { (*obj).marked.load(Ordering::Acquire) };
        if color == WHITE {
            addresses.remove(&(obj as usize));
            // SAFETY: as above; the cell goes back to the free list.
            // Plain floats have a Copy payload with no destructor, so they
            // bypass the generic payload-drop/layout path.
            let is_float = unsafe { (*obj).kind == crate::value::KIND_FLOAT };
            if is_float {
                pool.release_float(obj);
            } else {
                unsafe { pool.release(obj) };
            }
            freed += 1;
            false
        } else {
            unsafe { (*obj).marked.store(WHITE, Ordering::Release) };
            true
        }
    });

    // The index lost the freed addresses above and keeps the survivors: a
    // collection no longer rebuilds it from every live object.
    objects.reserve(headroom);

    // A tracked finalizer record must not outlive its cell: the pool may hand
    // the address to a new object, which must be finalizable again.
    forget_finalized_local(addresses);

    if capacity_is_oversized(objects.capacity(), objects.len() + headroom) {
        objects.shrink_to_fit();
        objects.reserve(headroom);
    }
    freed
}

/// Removes every white object from the shared registry and hands it back for
/// the caller to drop.
///
/// Runs under the heap lock but with the mutators running. Only the collector
/// removes registry entries, and the returned objects are unreachable: the
/// final rescan ran with every other thread parked, and any edge stored
/// afterwards marked its child grey through [`write_barrier_edge`], so no live
/// object can point at a white one. Survivors are reset to white so the next
/// cycle starts from a clean heap; objects allocated during the sweep are
/// grey and survive as well.
///
/// No cell is released here: the caller drops the payloads outside every
/// lock, so releasing a large payload never blocks an allocator or a mutator,
/// and returns the cells to the pool in the brief final heap-lock window.
fn partition_whites(heap: &mut HeapState) -> Vec<*mut HydroObj> {
    let objects = std::mem::take(&mut heap.objects);
    let mut whites = Vec::new();
    let mut live = Vec::with_capacity(objects.len());
    for obj in objects {
        // SAFETY: every registered pointer came from `ObjectPool::allocate`
        // in `register_box` and is live. Colours are changed at runtime only
        // by this collector and by the barrier colouring a newly allocated
        // object grey; the load is atomic, so the partition sees one of them.
        let color = unsafe { (*obj).marked.load(Ordering::Acquire) };
        if color == WHITE {
            heap.addresses.remove(&(obj as usize));
            whites.push(obj);
        } else {
            // SAFETY: as above; the object survives this collection.
            unsafe { (*obj).marked.store(WHITE, Ordering::Release) };
            live.push(obj);
        }
    }
    heap.objects = live;
    // Keep room for the allocations up to the next collection: shrinking to
    // the survivors made every cycle regrow (and rehash) the registry.
    let headroom = heap.threshold.min(1 << 20);
    heap.objects.reserve(headroom);

    whites
}

/// Marks `word` as a root if it looks like one of our tagged heap pointers.
fn mark_word(word: usize, addresses: &AddressSet) {
    if word & TAG_MASK as usize != TAG_HEAP as usize {
        return;
    }
    let addr = word & !(TAG_MASK as usize);
    if addr == 0 || !addresses.contains(&addr) {
        // Not a registered object: a conservative false positive at worst.
        return;
    }
    mark_grey(addr);
}

/// Traces the children of a grey object and turns it black.
///
/// Mutable containers (list/dict/set) are read under the graph lock and
/// queues under their item mutex; the black transition happens *inside* that
/// critical section so a concurrent mutation cannot slip between "children
/// read" and "black" and lose its insertion barrier. Tuples, iterator targets,
/// thread/process targets and arguments are immutable and need no lock.
///
/// # Safety
///
/// `addr` must denote a live `HydroObj`.
unsafe fn trace(addr: usize) {
    let obj = &*(addr as *const HydroObj);
    match obj.kind {
        crate::value::KIND_LIST
        | crate::value::KIND_DICT
        | crate::value::KIND_SET
        | crate::value::KIND_DEFAULTDICT
        | crate::value::KIND_DEQUE
        | crate::value::KIND_LRU_CACHE
        | crate::value::KIND_ARG_PARSER
        | crate::value::KIND_NAMESPACE
        | crate::value::KIND_STR_BUILDER
        | crate::value::KIND_CELL => {
            let _graph = graph_lock();
            if obj.marked.load(Ordering::Acquire) != GREY {
                return;
            }
            match obj.data_ref() {
                ObjDataRef::List(items) => {
                    for &item in items {
                        mark_value(item);
                    }
                }
                ObjDataRef::Dict(dict) => {
                    // Tombstones carry `NONE` sentinels; only live entries
                    // are GC edges.
                    for (key, value) in dict.live_entries() {
                        mark_value(key);
                        mark_value(value);
                    }
                }
                ObjDataRef::Set(data) => {
                    // Tombstones carry `NONE` sentinels; only live items are
                    // GC edges.
                    for item in data.live_items() {
                        mark_value(item);
                    }
                }
                ObjDataRef::DefaultDict(state) => {
                    if state.factory != crate::value::NONE {
                        mark_value(state.factory);
                    }
                    for (key, item) in state.pairs.live_entries() {
                        mark_value(key);
                        mark_value(item);
                    }
                }
                ObjDataRef::Deque(state) => {
                    // Dead front slots are ignored; only live items are GC
                    // edges. The graph lock is held above, so the state
                    // cannot change before the black transition.
                    for &item in state.live_items() {
                        mark_value(item);
                    }
                }
                ObjDataRef::LruCache(state) => {
                    // The cache dict keeps its keys; the native nodes hold the
                    // cached values and keys too. Evicted/cleared nodes store
                    // `NONE`, so every node edge is safe to mark.
                    mark_value(state.cache);
                    mark_value(state.wrapped);
                    for node in &state.nodes {
                        mark_value(node.key);
                        mark_value(node.value);
                    }
                }
                ObjDataRef::ArgParser(parser) => {
                    if parser.formatter_class != crate::value::NONE {
                        mark_value(parser.formatter_class);
                    }
                    if parser.argument_default != crate::value::NONE {
                        mark_value(parser.argument_default);
                    }
                    for spec in &parser.options {
                        if spec.type_fn != crate::value::NONE {
                            mark_value(spec.type_fn);
                        }
                        if spec.default != crate::value::NONE {
                            mark_value(spec.default);
                        }
                        if spec.const_value != crate::value::NONE {
                            mark_value(spec.const_value);
                        }
                        if let Some(choices) = &spec.choices {
                            for &choice in choices {
                                mark_value(choice);
                            }
                        }
                    }
                    for &(_, item) in &parser.defaults {
                        mark_value(item);
                    }
                    if let Some(subparsers) = &parser.subparsers {
                        for entry in &subparsers.parsers {
                            mark_value(entry.parser);
                        }
                    }
                }
                ObjDataRef::Namespace(namespace) => {
                    for &(_, item) in &namespace.pairs {
                        mark_value(item);
                    }
                }
                ObjDataRef::Cell(value) => mark_value(value),
                // A builder only holds a tagged value after the generic
                // concatenation path; the growing text is native state.
                ObjDataRef::StrBuilder(crate::value::StrBuilderState::Materialized(value)) => {
                    mark_value(*value);
                }
                ObjDataRef::StrBuilder(crate::value::StrBuilderState::Building(_)) => {}
                _ => {}
            }
            mark_black(addr);
        }
        crate::value::KIND_QUEUE => {
            if obj.marked.load(Ordering::Acquire) != GREY {
                return;
            }
            let ObjDataRef::Queue(queue) = obj.data_ref() else {
                mark_black(addr);
                return;
            };
            // Blocking queue operations release this mutex before parking and
            // never allocate while holding it, so it is available here. The
            // black transition stays inside the critical section.
            let items = queue.trace_items();
            for &item in items.iter() {
                mark_value(item);
            }
            mark_black(addr);
        }
        crate::value::KIND_CLASS => {
            if obj.marked.load(Ordering::Acquire) != GREY {
                return;
            }
            let ObjDataRef::Class(state) = obj.data_ref() else {
                mark_black(addr);
                return;
            };
            mark_value(state.base);
            for &base in &state.bases {
                mark_value(base);
            }
            for &ancestor in &state.mro {
                mark_value(ancestor);
            }
            if state.metaclass != crate::value::NONE {
                mark_value(state.metaclass);
            }
            for &(_, function, _) in &state.methods {
                mark_value(function);
            }
            for &(_, value) in &state.attrs {
                mark_value(value);
            }
            state.overlay.trace_values(&mut mark_value);
            mark_black(addr);
        }
        crate::value::KIND_INSTANCE => {
            if obj.marked.load(Ordering::Acquire) != GREY {
                return;
            }
            let ObjDataRef::Instance(state) = obj.data_ref() else {
                mark_black(addr);
                return;
            };
            mark_value(state.class);
            state.attrs.trace_values(&mut mark_value);
            for field in obj.native_fields().into_iter().flatten() {
                mark_value(field.load(Ordering::Acquire));
            }
            // A weak reference holds its callback as a strong edge even if a
            // user overwrote `__callback__`; the side table is authoritative.
            mark_weakref_callback(addr);
            mark_black(addr);
        }
        _ => {
            if obj.marked.load(Ordering::Acquire) != GREY {
                return;
            }
            match obj.data_ref() {
                // An iterator's target is immutable; its index belongs to the
                // owning loop and is not a GC edge.
                ObjDataRef::Iter(state) => mark_value(state.target),
                ObjDataRef::Tuple(items) => {
                    for &item in items {
                        mark_value(item);
                    }
                }
                // Template payloads are immutable after construction, so their
                // literal strings and interpolations are stable GC edges; an
                // interpolation traces its value and format-spec string.
                ObjDataRef::Template(state) => {
                    for &string in &state.strings {
                        mark_value(string);
                    }
                    for &interpolation in &state.interpolations {
                        mark_value(interpolation);
                    }
                }
                ObjDataRef::Interpolation(state) => {
                    mark_value(state.value);
                    mark_value(state.format_spec);
                }
                // A view observes its exporter live, so the exporter is a
                // stable edge: `release()` only drops it.
                ObjDataRef::MemoryView(state) => {
                    mark_value(state.buffer);
                    if state.owner != crate::value::NONE {
                        mark_value(state.owner);
                    }
                    if state.owned_view != crate::value::NONE {
                        mark_value(state.owned_view);
                    }
                }
                // A dict view is live over its dict.
                ObjDataRef::DictView(state) => mark_value(state.dict),
                ObjDataRef::Super(state) => {
                    mark_value(state.class);
                    mark_value(state.object);
                }
                // A user-defined exception traces its class identity, the
                // exception chaining edges of its native payload and its
                // instance attribute table.
                ObjDataRef::ExcInstance(state) => {
                    mark_value(state.class);
                    if let Some(cause) = state.data.cause {
                        mark_value(cause);
                    }
                    if let Some(context) = state.data.context {
                        mark_value(context);
                    }
                    // The original extension exception instance is a GC edge
                    // too; its payload owns one C reference.
                    if let Some(object) = state.data.object {
                        mark_value(object);
                    }
                    // `args` keeps the original constructor arguments.
                    for &value in &state.data.arg_values {
                        mark_value(value);
                    }
                    // Keyword-backed payload (ExceptionGroup's `$exceptions`
                    // tuple, `AttributeError.name`, ...) is also a GC edge.
                    for &(_, value) in &state.data.keywords {
                        mark_value(value);
                    }
                    mark_traceback_log(&state.data.traceback_log);
                    state.attrs.trace_values(&mut mark_value);
                }
                // Built-in descriptors wrap their target and, for
                // `property`, the optional setter/deleter plus the writable
                // attribute table a blank `property()` object collects.
                ObjDataRef::Descriptor(state) => {
                    mark_value(state.target);
                    if state.setter != crate::value::NONE {
                        mark_value(state.setter);
                    }
                    if state.deleter != crate::value::NONE {
                        mark_value(state.deleter);
                    }
                    state.attrs.trace_values(&mut mark_value);
                }
                // A bytearray holds native bytes only.
                ObjDataRef::ByteArray(_) => {}
                ObjDataRef::Thread(thread) => {
                    mark_value(thread.target);
                    for &arg in &thread.args {
                        mark_value(arg);
                    }
                    // Snapshot the dynamic attribute values and release the
                    // mutex before marking: a self-referential attribute would
                    // otherwise re-enter this trace with the lock held.
                    for value in thread.attr_values() {
                        mark_value(value);
                    }
                }
                ObjDataRef::Process(process) => {
                    mark_value(process.target);
                    for &arg in &process.args {
                        mark_value(arg);
                    }
                }
                ObjDataRef::Pool(pool) => {
                    // The queue vectors are immutable after construction.
                    for &queue in &pool.task_queues {
                        mark_value(queue);
                    }
                    for &queue in &pool.result_queues {
                        mark_value(queue);
                    }
                }
                ObjDataRef::CsvWriter(writer) => mark_value(writer.file),
                // A fiber owns its call arguments and result; its suspended
                // stack is registered as a separate root range. Join requests
                // reference the gathered tasks.
                ObjDataRef::Fiber(fiber) => {
                    fiber.trace(mark_value);
                }
                // Wrapper functions own their captured values; item getters
                // own their keys and partials own the callable and bound
                // arguments. Names of attribute getters are plain strings.
                ObjDataRef::Function(function) => {
                    // Mutators of `signature` (closure creation, `__defaults__`,
                    // `__code__`) take the same lock, so the vector is never
                    // read while it is replaced.
                    {
                        let _graph = graph_lock();
                        for param in &function.signature {
                            if let Some(default) = param.default {
                                mark_value(default);
                            }
                        }
                    }
                    // Assigned metadata slots and the attribute dictionary are
                    // GC edges, like CPython's function slots and `__dict__`.
                    // The snapshot is taken under the metadata lock, so a
                    // concurrent assignment cannot tear a value.
                    for edge in function.metadata.trace_edges().into_iter().flatten() {
                        mark_value(edge);
                    }
                    match &function.body {
                        FunctionBody::Wrapper { captures, .. } => {
                            for &capture in captures {
                                mark_value(capture);
                            }
                        }
                        FunctionBody::ItemGetter { keys } => {
                            for &key in keys {
                                mark_value(key);
                            }
                        }
                        FunctionBody::MethodCaller { args, .. } => {
                            for &arg in args {
                                mark_value(arg);
                            }
                        }
                        FunctionBody::Partial {
                            function: inner,
                            args,
                            keywords,
                        } => {
                            mark_value(*inner);
                            for &arg in args {
                                mark_value(arg);
                            }
                            for (_, value) in keywords {
                                mark_value(*value);
                            }
                        }
                        FunctionBody::ContextFunction { manager, function } => {
                            mark_value(*manager);
                            mark_value(*function);
                        }
                        FunctionBody::BoundMethod {
                            receiver, function, ..
                        } => {
                            mark_value(*receiver);
                            if *function != crate::value::NONE {
                                mark_value(*function);
                            }
                        }
                        // Exec-compiled functions resolve their check names
                        // against these mappings at call time, so both stay
                        // alive with the function.
                        FunctionBody::Exec { globals, locals, .. } => {
                            mark_value(*globals);
                            mark_value(*locals);
                        }
                        // Interpreter functions own their closure captures.
                        FunctionBody::Host { captures, .. } => {
                            for &capture in captures {
                                mark_value(capture);
                            }
                        }
                        FunctionBody::AttributeGetter { .. }
                        | FunctionBody::Identity
                        | FunctionBody::Native { .. }
                        | FunctionBody::Builtin(_)
                        // HNA functions own no Hydro values: the native
                        // registry roots the module value and its constants.
                        | FunctionBody::Hna { .. } => {}
                    }
                }
                // The explicit cause (`raise X from Y`) and the implicit
                // context are GC edges; `from None` stores no cause but may
                // keep the handled exception as a context.
                ObjDataRef::Exception(exception) => {
                    if let Some(cause) = exception.cause {
                        mark_value(cause);
                    }
                    if let Some(context) = exception.context {
                        mark_value(context);
                    }
                    for &(_, value) in &exception.keywords {
                        mark_value(value);
                    }
                    // `args` keeps the original constructor arguments as
                    // tagged values (see `exc::ExcData::arg_values`).
                    for &value in &exception.arg_values {
                        mark_value(value);
                    }
                    // The original extension exception instance is a GC edge
                    // too; its payload owns one C reference.
                    if let Some(object) = exception.object {
                        mark_value(object);
                    }
                    mark_traceback_log(&exception.traceback_log);
                }
                // A frame object owns its introspection record. The record is
                // Rust-side state the collector cannot otherwise see, so its
                // GC-visible children (the post-return `f_locals` snapshot and
                // a per-frame trace callback) are traced through the frame that
                // exposes them. A throwaway traceback therefore no longer
                // pins the snapshot with a process-wide global root.
                ObjDataRef::Code(state) => state.trace(mark_value),
                ObjDataRef::Frame(state) => {
                    // A retained frame keeps its whole `f_back` chain alive
                    // through the `parent` links, including the ended callers'
                    // locals snapshots (whose values are Rust-side and only
                    // traced here) and trace callbacks.
                    mark_frame_record(state.data.as_ref());
                }
                // Scalars, ranges, locks, events, cross-process
                // queues, files, csv readers, paths, compiled patterns and
                // matches hold no Hydro values.
                ObjDataRef::Str(_)
                | ObjDataRef::Float(_)
                | ObjDataRef::Range { .. }
                | ObjDataRef::Lock(_)
                | ObjDataRef::Event(_)
                | ObjDataRef::MpQueue(_)
                | ObjDataRef::File(_)
                | ObjDataRef::Bytes(_)
                | ObjDataRef::Random(_)
                | ObjDataRef::Path(_)
                | ObjDataRef::Pattern(_)
                | ObjDataRef::Match(_)
                | ObjDataRef::Socket(_)
                | ObjDataRef::SemLock(_)
                | ObjDataRef::CsvReader(_)
                | ObjDataRef::ExtFunction(_)
                | ObjDataRef::Capsule { .. }
                | ObjDataRef::ExtObject(_)
                | ObjDataRef::Module(_)
                | ObjDataRef::StdStream(_)
                | ObjDataRef::BigInt(_)
                | ObjDataRef::MemIo(_)
                | ObjDataRef::Complex(_) => {}
                // A string accumulator is traced with its own kind above,
                // where the graph lock protects its materialised edge.
                ObjDataRef::StrBuilder(_) => {}
                // The mutable containers were handled above; they cannot
                // appear here.
                ObjDataRef::List(_)
                | ObjDataRef::Dict(_)
                | ObjDataRef::Set(_)
                | ObjDataRef::DefaultDict(_)
                | ObjDataRef::Deque(_)
                | ObjDataRef::LruCache(_)
                | ObjDataRef::ArgParser(_)
                | ObjDataRef::Namespace(_)
                | ObjDataRef::Queue(_)
                | ObjDataRef::Class(_)
                | ObjDataRef::Instance(_)
                | ObjDataRef::Cell(_) => {}
            }
            mark_black(addr);
        }
    }
}

/// Conservatively scans the live native caller range of a running fiber, if
/// any.
///
/// The range starts at the resume frame, not at the bottom of the native
/// stack mapping, so returned frames below it cannot retain a tagged value
/// through a stale slot.
///
/// `exclude` holds the merged byte extents of the precise shadow frames and
/// ranges of the collection, so their slots are marked exactly instead of
/// being scanned again here.
fn scan_aux_stack(addresses: &AddressSet, exclude: &[(usize, usize)]) {
    // The auxiliary range only describes a caller stack while a fiber is
    // executing on its own stack. Outside a running fiber the normal stack
    // scan already covers the current native frames; scanning a stale range
    // there would only retain returned-frame slots.
    let running = crate::fiber::current_ptr().is_some_and(|ptr| unsafe { (*ptr).running });
    if !running {
        return;
    }
    for (low, high) in [AUX_MAIN.with(Cell::get), AUX_CTX.with(Cell::get)] {
        if high > low {
            scan_stack_excluding(low, high, addresses, exclude);
        }
    }
}

/// Conservatively scans the live fiber root ranges owned by this thread.
///
/// Local mode owns one heap but the process may run parallel unit tests, so
/// only fibers this thread drove take part in this collection. A range that
/// contains the collector's own stack pointer is the stack it runs on;
/// `sp..high` is already scanned by the caller, and the bytes below `sp` are
/// returned frames whose stale slots must not retain objects. The scan
/// therefore starts at `sp` for that range.
fn scan_suspended_stacks(sp: usize, addresses: &AddressSet, exclude: &[(usize, usize)]) {
    // Local mode owns one heap but the process may run parallel unit tests;
    // only fibers this thread drives are roots of this collection.
    scan_fiber_root_ranges(sp, addresses, exclude, Some(current_gc_token()));
}

/// Conservatively scans every live fiber root range in the process.
///
/// The caller must have stopped the world: a range is only stable while its
/// fiber cannot run (their `marked`/`done`/`running` flags are read directly
/// for the same reason), and the registry is held so a fiber cannot be dropped
/// between the state check and the scan.
///
/// `sp` is the collector's live stack pointer: a range containing it is the
/// stack the collector itself runs on (a collection triggered inside a fiber),
/// and only the bytes above `sp` are live there.
fn scan_fiber_root_ranges(
    sp: usize,
    addresses: &AddressSet,
    exclude: &[(usize, usize)],
    only_owner: Option<u64>,
) {
    let ranges = lock_fiber_ranges();
    for range in ranges.values().flat_map(|slots| slots.iter().flatten()) {
        let fiber = range.fiber as *const crate::fiber::FiberState;
        // SAFETY: the entry was registered by a live `FiberState` and is
        // removed under this lock before the payload (and its storage) is
        // dropped. The world is stopped, so the state flags cannot change;
        // local mode is single-threaded.
        let live = unsafe { crate::fiber::range_is_live(fiber, range.kind) };
        // A fiber that resumed another fiber from a native frame (`tuple(gen)`
        // inside a coroutine) stays `running`, but its stack is not the one the
        // collector runs on: the iterator and the partial result held by that
        // native frame live there, and only this scan can see them. The
        // saved stack pointer of a running fiber is stale, so the whole range
        // is scanned (a superset of the live part).
        let chain_member = !live
            && range.kind == crate::fiber::FiberRootKind::Stack
            && unsafe { crate::fiber::FiberState::is_running(fiber) }
            && !(range.low < sp && sp < range.high);
        if (!live && !chain_member) || range.high <= range.low {
            continue;
        }
        if let Some(owner) = only_owner {
            // SAFETY: a live fiber's drive token is an atomic word.
            if unsafe { crate::fiber::FiberState::drive_token_of(fiber) } != owner {
                continue;
            }
        }
        let mut low = range.low;
        if range.kind == crate::fiber::FiberRootKind::Stack {
            // A suspended fiber's live frames occupy `live_sp..stack_high`;
            // everything below is returned frames whose stale tagged slots
            // must not retain objects (and scanning them would dominate every
            // collection that has many suspended generators).
            // SAFETY: as above.
            let live_low = if chain_member {
                0
            } else {
                unsafe { crate::fiber::FiberState::live_stack_pointer(fiber) }
            };
            if live_low > low && live_low < range.high {
                low = live_low;
            }
        }
        if low < sp && sp < range.high {
            // A range containing the collector's own stack pointer is the
            // stack it runs on (a collection triggered inside a fiber); only
            // the bytes above `sp` are live there.
            low = sp;
        }
        if range.high > low {
            scan_stack_excluding(low, range.high, addresses, exclude);
        }
    }
}

/// Conservatively scans the native stack from `sp` (inclusive) up to `high`
/// (exclusive). Every aligned word is inspected; only tagged values whose
/// object is registered are marked.
///
/// `exclude` is a sorted, merged list of half-open byte ranges that belong to
/// precise frames/ranges. Those bytes are skipped: the precise marker already
/// visited every live slot there, so a scan would only see dead temporaries
/// the shadow frame has stopped reporting. The exclusion list is consumed
/// with a monotonic index that advances alongside `cursor`, keeping the scan
/// linear.
fn scan_stack_excluding(
    sp: usize,
    high: usize,
    addresses: &AddressSet,
    exclude: &[(usize, usize)],
) {
    let word_size = std::mem::size_of::<usize>();
    let mut cursor = sp & !(std::mem::align_of::<usize>() - 1);
    // The extents are sorted and disjoint. A heap with many suspended fibers
    // has as many extents as stacks, so each scan starts at its own.
    let mut excluded = exclude.partition_point(|&(_, end)| end <= cursor);
    while cursor + word_size <= high {
        while excluded < exclude.len() && exclude[excluded].1 <= cursor {
            excluded += 1;
        }
        if let Some(&(low, end)) = exclude.get(excluded) {
            if low <= cursor && cursor < end {
                // Jump past the whole precise extent; `end` is aligned by
                // construction (slot arrays are `i64`-aligned).
                cursor = end;
                continue;
            }
        }
        // SAFETY: `cursor` lies inside the current thread's stack mapping
        // (bounds obtained from `pthread_attr_getstack`); the load is a plain
        // machine word read that is opaque to the compiler, so it cannot
        // assume the stack slot holds an initialized `usize`.
        let word = unsafe { load_stack_word(cursor) };
        mark_word(word, addresses);
        cursor += word_size;
    }
}

/// Reads one machine word from `addr` without materializing a Rust reference.
///
/// Stack slots above the current stack pointer may be uninitialized. Reading
/// them via `ptr::read_unaligned::<usize>` would be undefined behavior, so the
/// load is expressed as inline assembly: a machine load whose result is
/// opaque to the compiler. The instruction does not write memory and preserves
/// flags. The compiler may allocate `value` and `addr` to the same register;
/// the resulting self-load is harmless.
///
/// # Safety
///
/// `addr` must point to readable memory for one word, which the caller
/// guarantees by staying inside the thread's stack mapping.
#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn load_stack_word(addr: usize) -> usize {
    let value: usize;
    // SAFETY: `addr` is readable (caller contract); the asm only loads one
    // word, touches no stack and preserves flags.
    unsafe {
        std::arch::asm!(
            "mov {}, [{}]",
            out(reg) value,
            in(reg) addr,
            options(readonly, nostack, preserves_flags)
        );
    }
    value
}

/// AArch64 variant of [`load_stack_word`].
///
/// # Safety
///
/// Same contract as the x86_64 variant: `addr` must be readable for one word.
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn load_stack_word(addr: usize) -> usize {
    let value: usize;
    // SAFETY: `addr` is readable (caller contract); the asm only loads one
    // word, touches no stack and preserves flags.
    unsafe {
        std::arch::asm!(
            "ldr {}, [{}]",
            out(reg) value,
            in(reg) addr,
            options(readonly, nostack, preserves_flags)
        );
    }
    value
}

/// Fallback for architectures without an inline-asm word load.
///
/// # Safety
///
/// Same contract as the x86_64 variant. These targets are unsupported run
/// targets and accept the theoretical uninitialized-memory caveat.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline]
unsafe fn load_stack_word(addr: usize) -> usize {
    unsafe { std::ptr::read_unaligned(addr as *const usize) }
}

// Stack bounds

/// Runs `f` with the calling thread's collector registration, without the
/// `Arc` clone of [`current_gc`] (this is on the per-resume path).
#[inline]
fn with_current_gc(f: impl FnOnce(&ThreadGc)) {
    GC_SELF.with(|cell| {
        if let Some(gc) = cell.borrow().as_ref() {
            f(gc);
        }
    });
}

/// Returns the auxiliary root ranges currently published by the calling
/// thread; both entries are `(0, 0)` while no fiber runs there.
///
/// While a fiber runs, the resumer's live native frames and the resumed
/// fiber's `caller_ctx` (which the context switch fills with the resumer's
/// callee-saved registers) are live but are not on the stack the collector
/// scans. The fiber module publishes them around the switch with
/// [`set_aux_stack`]; a nested resume keeps the outermost range because its
/// caller is another fiber whose stack is registered for its lifetime.
pub(crate) fn aux_stack() -> [(usize, usize); 2] {
    [AUX_MAIN.with(Cell::get), AUX_CTX.with(Cell::get)]
}

/// Cached native stack bounds of this thread, independent of an active fiber
/// override.
#[inline]
pub(crate) fn native_stack_bounds_cached() -> Option<(usize, usize)> {
    native_stack_bounds()
}

/// Publishes the auxiliary root ranges of a fiber resume (see [`aux_stack`]).
///
/// `low` must be the start of the live resumer frames, never the bottom of
/// the native stack mapping: the bytes below the resume frame are returned
/// frames whose stale slots must not retain objects. Passing `(0, 0)` clears
/// the ranges again once the resumer runs. In shared mode the ranges are
/// mirrored into the thread registration so a parked fiber can be scanned by
/// another thread's collector.
#[inline(always)]
pub(crate) fn set_aux_stack(low: usize, high: usize, ctx_low: usize, ctx_high: usize) {
    let ranges = [(low, high), (ctx_low, ctx_high)];
    AUX_MAIN.with(|slot| slot.set(ranges[0]));
    AUX_CTX.with(|slot| slot.set(ranges[1]));
    if shared() {
        publish_aux_stack(ranges);
    }
}

/// Fast-path publication of only the live native caller range; the context
/// range is already clear and only set by coroutine await suspension.
#[inline(always)]
pub(crate) fn set_aux_main(low: usize, high: usize) {
    AUX_MAIN.with(|slot| slot.set((low, high)));
    if shared() {
        publish_aux_main(low, high);
    }
}

/// Clears the native caller range after a generator resume; the context range
/// is untouched (zero across plain generator resumes).
#[inline(always)]
pub(crate) fn clear_aux_main() {
    // Local mode ignores the stale range outside a running fiber (see
    // scan_aux_stack), so only shared mode must publish/clear the mirror.
    if shared() {
        AUX_MAIN.with(|slot| slot.set((0, 0)));
        publish_aux_main(0, 0);
    }
}

/// Shared-heap mirror of [`set_aux_stack`], kept out of the local-mode hot
/// path.
#[inline(never)]
fn publish_aux_stack(ranges: [(usize, usize); 2]) {
    with_current_gc(|gc| {
        gc.aux_low.store(ranges[0].0, Ordering::Release);
        gc.aux_high.store(ranges[0].1, Ordering::Release);
        gc.aux2_low.store(ranges[1].0, Ordering::Release);
        gc.aux2_high.store(ranges[1].1, Ordering::Release);
    });
}

#[inline(never)]
fn publish_aux_main(low: usize, high: usize) {
    with_current_gc(|gc| {
        gc.aux_low.store(low, Ordering::Release);
        gc.aux_high.store(high, Ordering::Release);
    });
}

/// Publishes one conservative GC root range of a fiber object (its private
/// stack, its own saved registers, or the resumer's saved registers).
///
/// Registered once at creation and removed in `Drop`; the per-resume path does
/// not touch this registry. Whether the range is scanned is decided from the
/// fiber's state at collection time (see [`FiberRootRange`]).
pub(crate) fn register_fiber_range(
    fiber: *const crate::fiber::FiberState,
    kind: crate::fiber::FiberRootKind,
    low: usize,
    high: usize,
) {
    if fiber.is_null() || low == 0 || high <= low {
        return;
    }
    let owner = fiber as usize;
    let mut ranges = lock_fiber_ranges();
    let slots = ranges.entry(owner).or_insert([None; 3]);
    slots[fiber_root_slot(kind)] = Some(FiberRootRange {
        fiber: owner,
        kind,
        low,
        high,
    });
}

/// Removes every root range registered for `fiber`.
pub(crate) fn unregister_fiber_ranges(fiber: *mut crate::fiber::FiberState) {
    if fiber.is_null() {
        return;
    }
    let owner = fiber as usize;
    lock_fiber_ranges().remove(&owner);
}

/// The calling thread's effective stack bounds: the innermost fiber override
/// when one is active, the native stack otherwise.
pub(crate) fn stack_bounds() -> Option<(usize, usize)> {
    if let Some(bounds) = crate::fiber::current_stack_bounds() {
        return Some(bounds);
    }
    native_stack_bounds()
}

/// The OS thread's native stack bounds, ignoring any fiber override.
#[cfg(unix)]
#[inline]
fn native_stack_bounds() -> Option<(usize, usize)> {
    thread_local! {
        static NATIVE_BOUNDS: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    }
    // `resume_raw` asks for the caller stack high bound on every generator
    // resume. The fast path is one TLS read; the slow path queries
    // `pthread_getattr_np` once because a thread's native stack never moves.
    if let Some(bounds) = NATIVE_BOUNDS.with(Cell::get) {
        return Some(bounds);
    }
    let bounds = native_stack_bounds_slow();
    NATIVE_BOUNDS.with(|cell| cell.set(bounds));
    bounds
}

#[cfg(unix)]
#[cold]
fn native_stack_bounds_slow() -> Option<(usize, usize)> {
    // SAFETY: `attr` is initialized by `pthread_getattr_np`, queried with a
    // valid stackt pointer pair and destroyed exactly once. Failures are
    // reported as `None`; no pointers escape.
    unsafe {
        let mut attr = std::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
        if libc::pthread_getattr_np(libc::pthread_self(), attr.as_mut_ptr()) != 0 {
            return None;
        }
        // SAFETY: on success `pthread_getattr_np` initialized the attribute.
        let mut attr = attr.assume_init();
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let result = libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
        libc::pthread_attr_destroy(&mut attr);
        if result != 0 || addr.is_null() || size == 0 {
            return None;
        }
        let low = addr as usize;
        let high = low.saturating_add(size);
        // glibc places the static TLS block of a spawned thread at the top of
        // its stack mapping, above every frame. It holds the per-thread caches,
        // hundreds of KiB of words that are no roots.
        let tls = executable_tls_block();
        Some((low, if low < tls && tls < high { tls } else { high }))
    }
}

/// Address of the calling thread's instance of the main executable's TLS
/// segment, or 0 when there is none.
#[cfg(target_os = "linux")]
fn executable_tls_block() -> usize {
    unsafe extern "C" fn first_object(
        info: *mut libc::dl_phdr_info,
        _size: usize,
        block: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: the loader passes a live descriptor, and `block` is the
        // `usize` below. The main executable is always reported first.
        unsafe { *block.cast::<usize>() = (*info).dlpi_tls_data as usize };
        1
    }
    let mut block = 0usize;
    // SAFETY: the callback matches the expected signature and only writes to
    // `block`, which outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(first_object), (&raw mut block).cast()) };
    block
}

#[cfg(all(unix, not(target_os = "linux")))]
fn executable_tls_block() -> usize {
    0
}

#[cfg(not(unix))]
fn native_stack_bounds() -> Option<(usize, usize)> {
    // Without a portable stack-bounds API the collector conservatively
    // declines to run (objects are simply leaked).
    None
}

// Register dump

/// Marks every word of the register dump returned by [`spill_registers`].
fn mark_captured_registers(addresses: &AddressSet) {
    for register in spill_registers() {
        mark_word(register, addresses);
    }
}

/// Dumps all general-purpose registers of the calling convention into a
/// stack-local buffer using a single `asm!` block.
///
/// Invariant: every value that only lives in a register at collection time is
/// preserved. Either one of the stores captures it verbatim, or the compiler
/// chose that register to hold `regs.as_mut_ptr()`. In the latter case the
/// register's previous live value must have been spilled to the stack before
/// the asm block (the pointer is an input operand, so the value is live up to
/// that point), and [`scan_stack_excluding`] covers that spill slot. All
/// other GPRs are captured verbatim. Because the whole buffer is marked, no
/// register needs special casing.
///
/// No clobbers are declared: the block only reads registers and writes the
/// buffer through the pointer. Default asm options are kept so the memory
/// writes are modeled for the optimizer.
#[cfg(target_arch = "x86_64")]
fn spill_registers() -> [usize; 16] {
    let mut regs = [0usize; 16];
    // SAFETY: the block stores 16 word-sized registers into the 16-word local
    // buffer; its address is valid, aligned and writable. No other memory is
    // accessed. The registers read are the live ones at this point, which is
    // exactly the intent.
    unsafe {
        std::arch::asm!(
            "mov [{out} + 0], rax",
            "mov [{out} + 8], rbx",
            "mov [{out} + 16], rcx",
            "mov [{out} + 24], rdx",
            "mov [{out} + 32], rsi",
            "mov [{out} + 40], rdi",
            "mov [{out} + 48], rbp",
            "mov [{out} + 56], rsp",
            "mov [{out} + 64], r8",
            "mov [{out} + 72], r9",
            "mov [{out} + 80], r10",
            "mov [{out} + 88], r11",
            "mov [{out} + 96], r12",
            "mov [{out} + 104], r13",
            "mov [{out} + 112], r14",
            "mov [{out} + 120], r15",
            out = in(reg) regs.as_mut_ptr(),
        );
    }
    regs
}

/// AArch64 variant of [`spill_registers`]: `x0..x30` and `sp` into 32 words.
///
/// The same invariant applies: a register selected to hold the buffer pointer
/// has its live value spilled to the stack by the compiler.
#[cfg(target_arch = "aarch64")]
fn spill_registers() -> [usize; 32] {
    let mut regs = [0usize; 32];
    // SAFETY: the block stores 32 word-sized registers into the 32-word local
    // buffer; its address is valid, aligned and writable. No other memory is
    // accessed. The registers read are the live ones at this point, which is
    // exactly the intent.
    unsafe {
        std::arch::asm!(
            "str x0, [{out}, #0]",
            "str x1, [{out}, #8]",
            "str x2, [{out}, #16]",
            "str x3, [{out}, #24]",
            "str x4, [{out}, #32]",
            "str x5, [{out}, #40]",
            "str x6, [{out}, #48]",
            "str x7, [{out}, #56]",
            "str x8, [{out}, #64]",
            "str x9, [{out}, #72]",
            "str x10, [{out}, #80]",
            "str x11, [{out}, #88]",
            "str x12, [{out}, #96]",
            "str x13, [{out}, #104]",
            "str x14, [{out}, #112]",
            "str x15, [{out}, #120]",
            "str x16, [{out}, #128]",
            "str x17, [{out}, #136]",
            "str x18, [{out}, #144]",
            "str x19, [{out}, #152]",
            "str x20, [{out}, #160]",
            "str x21, [{out}, #168]",
            "str x22, [{out}, #176]",
            "str x23, [{out}, #184]",
            "str x24, [{out}, #192]",
            "str x25, [{out}, #200]",
            "str x26, [{out}, #208]",
            "str x27, [{out}, #216]",
            "str x28, [{out}, #224]",
            "str x29, [{out}, #232]",
            "str x30, [{out}, #240]",
            "str sp, [{out}, #248]",
            out = in(reg) regs.as_mut_ptr(),
        );
    }
    regs
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn spill_registers() -> [usize; 0] {
    // Unknown calling convention: rely on the stack scan only.
    []
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exc;
    use crate::value::KIND_STR;

    /// Serialises the stats tests: they inspect process-wide counters, and
    /// `reset_clears_counters` must not zero them while another stats test is
    /// measuring a delta. Other unit tests may still collect concurrently;
    /// the counters only ever grow, which the assertions tolerate.
    static STATS_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn stats_test_guard() -> MutexGuard<'static, ()> {
        STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The graph lock must be reentrant on one thread: a container mutation
    /// holds it while user code (e.g. `__eq__`) may read a closure cell and
    /// take it again. The spawned thread leaks if the lock is not reentrant,
    /// which is why the wait is bounded instead of an unbounded `recv`.
    #[test]
    fn graph_lock_nests_on_one_thread() {
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let outer = graph_lock();
            {
                let _nested = graph_lock();
                let _deepest = graph_lock();
                tx.send(()).expect("graph lock test receiver dropped");
            }
            drop(outer);
        });
        rx.recv_timeout(Duration::from_secs(10))
            .expect("nested graph_lock() calls deadlocked");
        worker.join().expect("graph lock worker panicked");
        // The outermost drop must have released the mutex for this thread.
        drop(graph_lock());
    }

    #[test]
    fn collect_increments_counters() {
        let _guard = stats_test_guard();
        let before = gc_stats();
        let _ = collect_with_root(None);
        let after = gc_stats();
        assert!(after.collections > before.collections);
        assert!(after.pause_total_us >= before.pause_total_us);
        assert!(after.mark_total_us >= before.mark_total_us);
        assert!(after.sweep_total_us >= before.sweep_total_us);
        // The maximum can never exceed the accumulated total.
        assert!(after.pause_max_us <= after.pause_total_us);
    }

    #[test]
    fn snapshot_reports_live_objects() {
        let _guard = stats_test_guard();
        let tagged = allocate(KIND_STR, ObjData::Str(String::from("live").into()));
        let stats = gc_stats();
        // The object was registered on this thread's heap and stays reachable
        // through `tagged` for the rest of the test.
        assert!(stats.live_objects >= 1);
        assert_eq!(crate::value::as_str(tagged), Some("live"));
    }

    #[test]
    fn generated_frame_extent_is_excluded_from_the_conservative_scan() {
        // A dead tagged value that survives only in a generated frame's spill
        // area. The frame also registers its precise shadow slots, so the only
        // difference between the two scans below is the native extent record.
        let tagged = allocate(
            KIND_STR,
            ObjData::Str(String::from("dead-spill-tag").into()),
        );
        let address = cell_address(tagged);
        let mut frame = [crate::value::NONE; 8];
        frame[3] = tagged;
        let sp = frame.as_ptr() as usize;
        let high = sp + std::mem::size_of_val(&frame);
        let mut slots = [crate::value::NONE; 1];
        let token = roots::frame_push_sp(slots.as_mut_ptr(), slots.len(), sp, high);
        let precise = roots::snapshot_current();
        let record = precise.frames().last().expect("the frame was registered");
        assert_eq!(record.sp, sp);
        assert_eq!(record.stack_high, high);
        assert_eq!(record.used, 1);

        let mut addresses: AddressSet = AddressSet::default();
        addresses.insert(address);

        // Control: without the exclusions the raw spill word is a root.
        mark_cell(tagged, WHITE);
        clear_local_worklist();
        scan_stack_excluding(sp, high, &addresses, &[]);
        assert_eq!(
            color(tagged),
            GREY,
            "the conservative scan must see a raw tagged word"
        );
        mark_cell(tagged, WHITE);
        clear_local_worklist();

        // The generated frame extent covers the whole frame, spill slots
        // included, so the scan skips the stale word.
        let mut extents = Vec::new();
        push_precise_extents(&precise, &mut extents);
        let exclusions = merge_extents(extents);
        assert!(
            exclusions
                .iter()
                .any(|&(low, stop)| low <= sp && high <= stop),
            "the generated frame extent is missing from the exclusions"
        );
        scan_stack_excluding(sp, high, &addresses, &exclusions);
        assert_eq!(
            color(tagged),
            WHITE,
            "a dead tagged spill word was resurrected by the conservative scan"
        );

        roots::frame_pop(token);
        clear_local_worklist();
    }

    #[test]
    fn module_values_have_no_children_and_survive_collection() {
        let _guard = stats_test_guard();
        let module = crate::value::module_value(String::from("unittest"));
        // The module holds no Hydro edges; a collection with it as an explicit
        // root must neither trace a child nor free the object itself.
        let _ = collect_with_root(Some(module));
        assert_eq!(crate::value::type_name(module), "module");
        assert_eq!(
            crate::value::as_module(module).map(|state| state.name()),
            Some("unittest")
        );
    }

    #[test]
    fn release_marker_cannot_drop_permanent_roots() {
        let _guard = heap_reset_test_guard();
        // Registers the calling thread, so `add_thread_root` has a root set.
        reset();
        let keep = allocate(KIND_STR, ObjData::Str(String::from("keep").into()));
        let scoped = allocate(KIND_STR, ObjData::Str(String::from("scoped").into()));
        // A single scoped push is released by its enclosing marker, exactly
        // like a `root_values` entry.
        let single_marker = root_values(&[]);
        push_scoped_root(scoped);
        assert!(scoped_root_contains(scoped));
        release_roots(single_marker);
        assert!(!scoped_root_contains(scoped));
        // The marker exists *before* the permanent root is added: releasing it
        // must only truncate the scoped vector.
        let marker = root_values(&[]);
        add_thread_root(keep);
        add_thread_root(keep); // de-duplicated: one slot, not two
        assert_eq!(permanent_root_count(), 1);
        assert!(permanent_root_contains(keep));
        let scoped_marker = root_values(&[scoped]);
        assert!(scoped_root_contains(scoped));
        release_roots(scoped_marker);
        assert!(!scoped_root_contains(scoped));
        release_roots(marker);
        assert!(permanent_root_contains(keep));
        assert_eq!(permanent_root_count(), 1);
        assert_eq!(scoped_root_count(), 0);
        let _ = collect_with_root(None);
        assert!(crate::value::as_str(keep).is_some());
    }

    #[test]
    fn permanent_roots_reset_with_the_generation() {
        let _guard = heap_reset_test_guard();
        reset();
        let keep = allocate(KIND_STR, ObjData::Str(String::from("keep").into()));
        add_thread_root(keep);
        assert!(permanent_root_contains(keep));
        let before = generation();
        reset();
        assert_ne!(generation(), before);
        assert_eq!(permanent_root_count(), 0);
        assert_eq!(scoped_root_count(), 0);
        // A fresh run can root the same-tagged value again without inheriting
        // the previous generation's entry.
        let fresh = allocate(KIND_STR, ObjData::Str(String::from("keep").into()));
        add_thread_root(fresh);
        assert_eq!(permanent_root_count(), 1);
    }

    /// Untags a heap value into the raw cell address used by the registries.
    fn cell_address(value: i64) -> usize {
        (value & !TAG_MASK) as usize
    }

    /// Marks a registered cell black so the sweep keeps it.
    fn mark_survivor(value: i64) {
        mark_cell(value, BLACK);
    }

    /// Forces a cell's colour (tests that inspect the weak pass directly must
    /// not depend on a parallel collector's `MARKING` state).
    fn mark_cell(value: i64, color: u8) {
        // SAFETY: the caller registered the object in its own heap.
        unsafe {
            object_at(cell_address(value))
                .marked
                .store(color, Ordering::Release)
        };
    }

    /// Registers `label`'s string object in `heap` and returns its address.
    fn register_test_object(heap: &mut HeapState, label: &str) -> usize {
        let tagged = register_box(heap, KIND_STR, ObjData::Str(String::from(label).into()));
        cell_address(tagged)
    }

    /// A started generator needs closing; the collector's fiber path queues
    /// it as a fiber (not a `__del__` instance) and the close clears the flag
    /// later cycles use to avoid re-queueing it.
    #[test]
    fn unreachable_generator_is_queued_for_close() {
        let _guard = heap_reset_test_guard();
        reset();
        // The body never runs user code in this test; resuming it during
        // `close()` returns immediately.
        extern "C" fn empty_body(_argv: *const i64) -> i64 {
            crate::value::NONE
        }
        let gen = crate::value::fiber_generator_new(
            empty_body as *const () as usize,
            "g".to_string(),
            Vec::new(),
        )
        .expect("fiber stack");
        // A generator whose body never started has nothing to finalize.
        assert!(!crate::core::fiber::needs_finalization(gen));
        crate::value::fiber_state_mut(gen)
            .expect("generator payload")
            .started = true;
        assert!(crate::core::fiber::needs_finalization(gen));

        let addr = cell_address(gen);
        // SAFETY: `gen` was just registered on this heap.
        assert!(unsafe { fiber_at(addr) }.is_some());
        // SAFETY: as above.
        assert!(unsafe { instance_at(addr) }.is_none());
        let drive = crate::value::as_fiber(gen)
            .map(crate::core::fiber::FiberState::drive_token)
            .expect("fiber payload");
        assert!(queue_fiber(addr, gen, drive));
        {
            let state = lock_finalizers();
            let item = state
                .pending
                .iter()
                .find(|item| item.addr() == addr)
                .expect("generator queued");
            assert!(item.fiber);
            // Generators must not enter the instance bookkeeping behind
            // `gc.is_finalized`.
            assert!(!state.tracked.contains_key(&addr));
        }
        // Take the entry out exactly like `run_pending_finalizers` does before
        // calling close semantics; the fiber is pinned by `draining` there.
        {
            let mut state = lock_finalizers();
            let position = state
                .pending
                .iter()
                .position(|item| item.addr() == addr)
                .expect("generator queued");
            let item = state.pending.remove(position);
            PENDING_FINALIZERS.fetch_sub(1, Ordering::AcqRel);
            state.draining.push(item.instance);
        }
        // The drain routes a fiber entry to close semantics, which finishes
        // the body; `needs_finalization` then turns false, so a later
        // collection can never queue it again.
        assert!(crate::core::fiber::finalize_unreachable(gen));
        assert!(!crate::core::fiber::needs_finalization(gen));
        {
            let mut state = lock_finalizers();
            if let Some(position) = state.draining.iter().position(|&value| value == gen) {
                state.draining.swap_remove(position);
            }
        }
        // A reset drops any remaining bookkeeping together with the heap,
        // exactly as thread exit does, so no runnable finalizer is left
        // behind.
        reset();
    }

    /// Serialises and clears the process-wide weak table for one test.
    fn weak_guard() -> MutexGuard<'static, ()> {
        let guard = WEAK_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        weakref_tests_clear();
        CALLBACK_CALLS.store(0, Ordering::SeqCst);
        CALLBACK_LAST.store(0, Ordering::SeqCst);
        guard
    }

    static CALLBACK_CALLS: AtomicUsize = AtomicUsize::new(0);
    static CALLBACK_LAST: AtomicI64 = AtomicI64::new(0);

    unsafe extern "C" fn counting_callback(argv: *const i64) -> i64 {
        CALLBACK_CALLS.fetch_add(1, Ordering::SeqCst);
        if !argv.is_null() {
            // SAFETY: the caller passes one readable tagged argument.
            CALLBACK_LAST.store(unsafe { *argv }, Ordering::SeqCst);
        }
        crate::value::NONE
    }

    fn counting_callback_value() -> i64 {
        let entry: unsafe extern "C" fn(*const i64) -> i64 = counting_callback;
        crate::value::function_new_with_flags(entry as usize, 1, "weakref_callback".to_string(), 0)
    }

    /// The colour of a registered cell.
    fn color(value: i64) -> u8 {
        // SAFETY: the caller registered the object in a live heap.
        unsafe {
            object_at(cell_address(value))
                .marked
                .load(Ordering::Acquire)
        }
    }

    /// Registers a weakref directly in the side table as a private-heap entry,
    /// independent of whether another test has switched the process to shared
    /// mode or has a collection in flight.
    fn register_local_weak(reference: i64, target: i64) -> bool {
        let ref_addr = cell_address(reference);
        let target_addr = cell_address(target);
        if ref_addr == 0 || target_addr == 0 {
            return false;
        }
        lock_weak().refs.insert(
            ref_addr,
            WeakEntry {
                target: target_addr,
                callback: crate::value::NONE,
                hash: None,
                shared: false,
            },
        );
        true
    }

    /// Serialises finalizer tests: the queue, active pins and tracked records
    /// are process-wide, and each test drives the drain itself.
    static FINALIZER_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Finalizer invocations observed by `counting_finalizer`.
    static FINALIZER_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn finalizer_guard() -> MutexGuard<'static, ()> {
        let guard = FINALIZER_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        finalizers_reset();
        FINALIZER_CALLS.store(0, Ordering::SeqCst);
        guard
    }

    unsafe extern "C" fn counting_finalizer(_argv: *const i64) -> i64 {
        FINALIZER_CALLS.fetch_add(1, Ordering::SeqCst);
        crate::value::NONE
    }

    /// Registers `class` with a native `__del__` that counts invocations.
    fn counting_finalizer_class(name: &str) -> i64 {
        let function = crate::value::function_new_with_flags(
            counting_finalizer as *const () as usize,
            1,
            "del".to_string(),
            0,
        );
        crate::value::class_new_full(
            name.to_string(),
            crate::value::NONE,
            vec![(
                "__del__".to_string(),
                function,
                hydro_ir::MethodKind::Normal,
            )],
            Vec::new(),
        )
    }

    /// Runs the local resurrection pass over this test thread's heap.
    fn resurrect_thread_heap() {
        HEAP.with(|cell| {
            let heap = cell.borrow();
            resurrect_local_finalizers(&heap);
        });
    }

    /// Runs the local weak pass over this test thread's heap.
    fn clear_thread_weakrefs() {
        HEAP.with(|cell| {
            let heap = cell.borrow();
            let _ = clear_weakrefs_local(&heap);
        });
    }

    /// Whether `value` has a finalizer record, and whether it is cyclic
    /// garbage whose weak references are cleared before the method runs.
    fn finalizer_classification(value: i64) -> Option<(bool, bool)> {
        lock_finalizers()
            .tracked
            .get(&cell_address(value))
            .map(|record| (record.ran, record.clear_weak))
    }

    #[test]
    fn acyclic_finalizer_keeps_its_weakref_until_it_runs() {
        let _weak = weak_guard();
        let _finalizers = finalizer_guard();
        exc::init();

        // Acyclic receiver: queued but not force-cleared.
        let class = counting_finalizer_class("AcyclicFinalizer");
        mark_survivor(class);
        let instance = crate::value::instance_new(class);
        let reference = crate::value::list_new(Vec::new());
        assert!(register_local_weak(reference, instance));
        mark_cell(instance, WHITE);
        mark_survivor(reference);

        resurrect_thread_heap();
        assert_eq!(finalizer_classification(instance), Some((false, false)));
        assert_eq!(color(instance), GREY);
        clear_thread_weakrefs();
        assert_eq!(
            weakref_target_raw(reference),
            Some(instance),
            "an acyclic receiver keeps its weak reference armed for __del__"
        );

        assert!(run_pending_finalizers());
        assert_eq!(FINALIZER_CALLS.load(Ordering::SeqCst), 1);
        assert!(is_finalized(instance));

        // Resurrection: the settling pass finds the receiver reachable again,
        // so its weak reference stays valid.
        mark_cell(instance, BLACK);
        mark_survivor(reference);
        clear_thread_weakrefs();
        assert_eq!(weakref_target_raw(reference), Some(instance));

        // A receiver that did not resurrect is white when the settling pass
        // runs: its weak reference is cleared then, inside the same
        // `gc.collect()` call, and the sweep reclaims the cell.
        let doomed_class = counting_finalizer_class("AcyclicFinalizerDoomed");
        mark_survivor(doomed_class);
        let doomed = crate::value::instance_new(doomed_class);
        let doomed_ref = crate::value::list_new(Vec::new());
        assert!(register_local_weak(doomed_ref, doomed));
        mark_cell(doomed, WHITE);
        mark_survivor(doomed_ref);
        resurrect_thread_heap();
        assert_eq!(finalizer_classification(doomed), Some((false, false)));
        clear_thread_weakrefs();
        assert_eq!(weakref_target_raw(doomed_ref), Some(doomed));
        assert!(run_pending_finalizers());
        assert_eq!(FINALIZER_CALLS.load(Ordering::SeqCst), 2);
        assert!(is_finalized(doomed));

        // Settling pass: the sweep reset the survivor to white, the tracked
        // receiver is not queued again, and the weak reference is cleared
        // because the target is white now.
        mark_cell(doomed, WHITE);
        resurrect_thread_heap();
        assert_eq!(color(doomed), WHITE);
        assert!(!finalizers_pending());
        clear_thread_weakrefs();
        assert_eq!(
            weakref_target_raw(doomed_ref),
            Some(crate::value::NONE),
            "an unresurrected acyclic receiver loses its weak reference when settled"
        );
        clear_local_worklist();

        // Leave the process-wide tables as the next test expects them.
        finalizers_reset();
        weakref_tests_clear();
    }

    #[test]
    fn cyclic_finalizer_clears_its_weakref_before_it_runs() {
        let _weak = weak_guard();
        let _finalizers = finalizer_guard();
        exc::init();

        let class = counting_finalizer_class("CyclicFinalizer");
        mark_survivor(class);
        let instance = crate::value::instance_new(class);
        // `self.ref = self` makes the receiver part of a white cycle.
        crate::value::instance_setattr(instance, "ref".to_string(), instance);
        let reference = crate::value::list_new(Vec::new());
        assert!(register_local_weak(reference, instance));
        mark_cell(instance, WHITE);
        mark_survivor(reference);

        resurrect_thread_heap();
        assert_eq!(finalizer_classification(instance), Some((false, true)));
        assert_eq!(color(instance), GREY);
        clear_thread_weakrefs();
        assert_eq!(
            weakref_target_raw(reference),
            Some(crate::value::NONE),
            "cyclic garbage loses its weak references before __del__ runs"
        );

        assert!(run_pending_finalizers());
        assert_eq!(FINALIZER_CALLS.load(Ordering::SeqCst), 1);
        assert!(is_finalized(instance));
        clear_local_worklist();

        finalizers_reset();
        weakref_tests_clear();
    }

    #[test]
    fn slice_cycle_is_traced_and_classified_as_cyclic() {
        let _weak = weak_guard();
        exc::init();

        let class = crate::value::class_new(
            "SliceCycleObject".to_string(),
            crate::value::NONE,
            Vec::new(),
        );
        mark_survivor(class);
        let object = crate::value::instance_new(class);
        let slice = crate::core::builtins::slice_new(&[object]);
        crate::value::instance_setattr(object, "s".to_string(), slice);
        if let Some(slice_class) = crate::value::instance_class_value(slice) {
            mark_survivor(slice_class);
        }

        // The slice traces its `start` operand: tracing the slice queues the
        // instance it refers to.
        mark_cell(slice, GREY);
        mark_cell(object, WHITE);
        // SAFETY: both cells live in this thread's heap.
        unsafe { trace(cell_address(slice)) };
        assert_eq!(color(object), GREY, "slice.start must be a traced GC edge");
        drain_worklist();
        assert_eq!(color(object), BLACK);
        assert_eq!(color(slice), BLACK);

        // With no roots, the object and its slice form a collectable cycle;
        // the structural classifier must treat it as cyclic garbage.
        mark_cell(object, WHITE);
        mark_cell(slice, WHITE);
        let cyclic = HEAP.with(|cell| {
            let heap = cell.borrow();
            // SAFETY: the thread's heap is stable, both cells are white.
            unsafe { is_white_cycle(cell_address(object), &heap.addresses) }
        });
        assert!(cyclic, "object <-> slice must be a cycle");

        weakref_tests_clear();
    }

    #[test]
    fn weak_reference_does_not_trace_its_target() {
        let _guard = weak_guard();
        let mut heap = HeapState::new();
        let target = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let reference = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        assert!(register_local_weak(reference, target));
        assert_eq!(weakref_target_raw(reference), Some(target));

        // Tracing the reference must not reach the target through the side
        // table: the weak edge is not part of the object graph.
        mark_cell(target, WHITE);
        mark_cell(reference, GREY);
        // SAFETY: both cells were just registered in `heap` and the reference
        // is grey; trace it directly (no worklist shared with a possibly
        // concurrent collector).
        unsafe { trace(cell_address(reference)) };
        assert_eq!(color(reference), BLACK);
        assert_eq!(color(target), WHITE);
    }

    #[test]
    fn collecting_the_target_clears_the_reference() {
        let _guard = weak_guard();
        let mut heap = HeapState::new();
        let target = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let reference = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        assert!(register_local_weak(reference, target));
        // Only the reference survives the mark phase.
        mark_cell(target, WHITE);
        mark_survivor(reference);

        let _ = clear_weakrefs_local(&heap);
        assert_eq!(weakref_target_raw(reference), Some(crate::value::NONE));
        assert_eq!(sweep(&mut heap), 1);
        // The reference object itself is still alive and resolves to None.
        assert_eq!(weakref_target_raw(reference), Some(crate::value::NONE));
        assert!(heap.addresses.contains(&cell_address(reference)));
        assert!(!heap.addresses.contains(&cell_address(target)));
    }

    #[test]
    fn weak_reference_to_a_live_target_resolves() {
        let _guard = weak_guard();
        let mut heap = HeapState::new();
        let target = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let reference = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        assert!(register_local_weak(reference, target));
        mark_survivor(reference);
        mark_survivor(target);

        let _ = clear_weakrefs_local(&heap);
        assert_eq!(sweep(&mut heap), 0);
        assert_eq!(weakref_target_raw(reference), Some(target));
        assert_eq!(weakref_count(target), 1);
    }

    #[test]
    fn collected_reference_is_dropped_from_the_table() {
        let _guard = weak_guard();
        let mut heap = HeapState::new();
        let target = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let reference = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        assert!(register_local_weak(reference, target));
        // The reference is white; the target survives.
        mark_cell(reference, WHITE);
        mark_survivor(target);

        let _ = clear_weakrefs_local(&heap);
        assert_eq!(weakref_target_raw(reference), None);
        assert_eq!(sweep(&mut heap), 1);
        assert_eq!(weakref_count(target), 0);
    }

    #[test]
    fn weak_reference_in_a_cycle_does_not_pin_it() {
        let _guard = weak_guard();
        let mut heap = HeapState::new();
        // Two lists pointing at each other form an unreachable cycle.
        let first = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let second = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(vec![first]),
        );
        if let Some(mut items) = crate::value::list_items_mut(first) {
            items.push(second);
        }
        let reference = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        assert!(register_local_weak(reference, first));
        mark_cell(first, WHITE);
        mark_cell(second, WHITE);
        mark_survivor(reference);

        let _ = clear_weakrefs_local(&heap);
        assert_eq!(weakref_target_raw(reference), Some(crate::value::NONE));
        // Both members of the cycle are collected; the weak reference and its
        // non-owning edge do not retain either of them.
        assert_eq!(sweep(&mut heap), 2);
    }

    #[test]
    fn weakref_callback_runs_once_when_the_target_dies() {
        let _guard = weak_guard();
        let mut heap = HeapState::new();
        let target = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let reference = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let callback = counting_callback_value();
        assert!(weakref_register_with_callback(reference, target, callback));
        assert!(!weakref_callbacks_pending());

        // The target dies; the reference survives this cycle.
        mark_cell(target, WHITE);
        mark_survivor(reference);
        let resurrect = clear_weakrefs_local(&heap);
        assert_eq!(resurrect, vec![cell_address(reference)]);
        assert!(weakref_callbacks_pending());
        assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 0);

        run_pending_weakref_callbacks();
        assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(CALLBACK_LAST.load(Ordering::SeqCst), reference);

        // Nothing is armed any more: clearing and draining again is a no-op.
        let _ = clear_weakrefs_local(&heap);
        run_pending_weakref_callbacks();
        assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 1);
        assert!(!weakref_callbacks_pending());

        assert_eq!(sweep(&mut heap), 1);
        assert!(heap.addresses.contains(&cell_address(reference)));
    }

    #[test]
    fn weakref_callback_receives_an_unreachable_reference() {
        let _guard = weak_guard();
        let mut heap = HeapState::new();
        let target = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let reference = register_box(
            &mut heap,
            crate::value::KIND_LIST,
            ObjData::List(Vec::new()),
        );
        let callback = counting_callback_value();
        assert!(weakref_register_with_callback(reference, target, callback));

        // Both the target and the reference are white this cycle. The callback
        // still runs (with the reference) before either cell is released.
        mark_cell(target, WHITE);
        mark_cell(reference, WHITE);
        let resurrect = clear_weakrefs_local(&heap);
        assert_eq!(resurrect, vec![cell_address(reference)]);
        // The entry (and the hash cached in it) outlives the callback.
        assert_eq!(weakref_target_raw(reference), Some(crate::value::NONE));
        run_pending_weakref_callbacks();
        assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(CALLBACK_LAST.load(Ordering::SeqCst), reference);
        assert_eq!(sweep(&mut heap), 2);
    }

    #[test]
    fn only_weakrefable_values_are_accepted() {
        let _guard = weak_guard();
        exc::init();
        let class = crate::value::class_new(String::from("C"), crate::value::NONE, Vec::new());
        let instance = crate::value::instance_new(class);
        assert!(weakref_supported(instance));
        assert!(!weakref_supported(crate::value::encode_int(1).unwrap()));
        assert!(!weakref_supported(crate::value::list_new(Vec::new())));
        assert!(!exc::pending());
    }

    #[test]
    fn capacity_shrink_policy_is_conservative() {
        // Small registries never shrink: the next collection refills them.
        assert!(!capacity_is_oversized(0, 0));
        assert!(!capacity_is_oversized(1024, 0));
        assert!(!capacity_is_oversized(1024, 100));
        assert!(!capacity_is_oversized(4092, 1023));
        // Four times the live length (or the 1024 floor) is still tolerable.
        assert!(!capacity_is_oversized(4096, 1024));
        assert!(!capacity_is_oversized(8192, 2048));
        // Grossly oversized allocations are returned.
        assert!(capacity_is_oversized(4097, 1024));
        assert!(capacity_is_oversized(8193, 2048));
        assert!(capacity_is_oversized(4096, 0));
    }

    #[test]
    fn sweep_keeps_address_index_exact() {
        let mut heap = HeapState::new();
        // Two white (unreachable garbage) and two black (survivors).
        let garbage_a = register_test_object(&mut heap, "garbage a");
        let garbage_b = register_test_object(&mut heap, "garbage b");
        let live_a_tagged = register_box(
            &mut heap,
            KIND_STR,
            ObjData::Str(String::from("live a").into()),
        );
        let live_b_tagged = register_box(
            &mut heap,
            KIND_STR,
            ObjData::Str(String::from("live b").into()),
        );
        let live_a = cell_address(live_a_tagged);
        let live_b = cell_address(live_b_tagged);
        mark_survivor(live_a_tagged);
        mark_survivor(live_b_tagged);

        // No growth headroom: this test pins the exact reuse of the allocations.
        heap.threshold = 0;
        let objects_capacity = heap.objects.capacity();

        let freed = sweep(&mut heap);
        assert_eq!(freed, 2);
        assert_eq!(heap.objects.len(), 2);
        // The rebuilt index matches the live registry exactly: no freed
        // address survives and no survivor lost its entry.
        let registered: AddressSet = heap.objects.iter().map(|&obj| obj as usize).collect();
        assert_eq!(
            registered,
            [live_a, live_b].into_iter().collect::<AddressSet>()
        );
        assert_eq!(heap.addresses, registered);
        assert_eq!(heap.addresses.len(), heap.objects.len());
        assert!(!heap.addresses.contains(&garbage_a));
        assert!(!heap.addresses.contains(&garbage_b));
        // Survivors were reset to white for the next cycle.
        for &obj in &heap.objects {
            // SAFETY: every registered pointer is live.
            assert_eq!(unsafe { (*obj).marked.load(Ordering::Acquire) }, WHITE);
        }
        // The rebuild reuses both allocations; the normal path neither
        // reallocates the index nor shrinks the registries.
        assert_eq!(heap.objects.capacity(), objects_capacity);

        // A collection where every object is garbage empties both registries;
        // the index rebuild must not leave stale addresses behind.
        let freed = sweep(&mut heap);
        assert_eq!(freed, 2);
        assert!(heap.objects.is_empty());
        assert!(heap.addresses.is_empty());
    }

    #[test]
    fn reset_clears_counters() {
        let _guard = stats_test_guard();
        // Force collections on this thread's private heap so every counter
        // has something to clear.
        for _ in 0..3 {
            let _ = collect_with_root(None);
        }
        let before = gc_stats();
        assert!(before.collections >= 3);

        reset_gc_stats();
        let after = gc_stats();
        // Other unit tests share the process-wide counters and run in
        // parallel, so another test may complete a collection between the
        // reset and this snapshot. The counters only ever grow; a reset must
        // still erase the collections forced above.
        assert!(
            after.collections < before.collections,
            "reset did not clear the collection counter: before={}, after={}",
            before.collections,
            after.collections
        );
    }

    // ---- adaptive threshold controller ----

    const MIN: usize = 10_000;
    const MAX: usize = 131_072;

    #[test]
    fn adaptive_factor_is_clamped() {
        // Massive overhead (1 s per 1 ms) clamps to the upper factor.
        assert_eq!(adaptive_factor(1_000_000, 1_000, 5), MAX_FACTOR);
        // No overhead (10 s interval) clamps to the lower factor.
        assert_eq!(adaptive_factor(0, 10_000_000, 5), MIN_FACTOR);
        // Exactly the target gives 1.0.
        assert_eq!(adaptive_factor(500, 10_000, 5), FACTOR_SCALE);
        // 2% overhead against a 5% target is 0.4, clamped up to 0.75.
        assert_eq!(adaptive_factor(100, 10_000, 5), MIN_FACTOR);
        // 10% overhead at a 5% target is 2.0, clamped to 1.5.
        assert_eq!(adaptive_factor(1_000, 10_000, 5), MAX_FACTOR);
        // 10% overhead at a 20% target is 0.5, clamped up to 0.75.
        assert_eq!(adaptive_factor(1_000, 10_000, 20), MIN_FACTOR);
    }

    #[test]
    fn adaptive_threshold_raises_on_high_overhead() {
        // 20% of the interval spent collecting against a 5% target.
        let next = adapt_threshold(MIN, MIN, MAX, 5, 2_000, 10_000);
        assert_eq!(next, 15_000);
    }

    #[test]
    fn adaptive_threshold_lowers_on_low_overhead() {
        // 1% of the interval spent collecting against a 5% target.
        let next = adapt_threshold(20_000, 1_000, MAX, 5, 100, 10_000);
        assert_eq!(next, 15_000);
    }

    #[test]
    fn adaptive_threshold_keeps_the_dead_zone() {
        // Exactly on target.
        assert_eq!(adapt_threshold(20_000, 1_000, MAX, 5, 500, 10_000), 20_000);
        // 10% above target: still inside the dead zone.
        assert_eq!(adapt_threshold(20_000, 1_000, MAX, 5, 550, 10_000), 20_000);
        // 10% below target.
        assert_eq!(adapt_threshold(20_000, 1_000, MAX, 5, 450, 10_000), 20_000);
        // More than 10% below target does adjust.
        assert_eq!(adapt_threshold(20_000, 1_000, MAX, 5, 400, 10_000), 16_000);
    }

    #[test]
    fn adaptive_threshold_clamps_to_bounds() {
        // A large upward step is capped at the maximum.
        assert_eq!(adapt_threshold(100_000, MIN, MAX, 5, 9_000, 10_000), MAX);
        // A large downward step is floored at the minimum.
        assert_eq!(adapt_threshold(MIN, MIN, MAX, 5, 10, 10_000), MIN);
        // Malformed bounds (max below min) collapse to the lower bound and
        // never produce an out-of-range value.
        assert_eq!(
            adapt_threshold(50_000, 20_000, 5_000, 5, 9_000, 10_000),
            20_000
        );
    }

    #[test]
    fn adaptive_threshold_ignores_short_intervals() {
        assert_eq!(adapt_threshold(20_000, MIN, MAX, 5, 9_000, 999), 20_000);
        assert_eq!(adapt_threshold(20_000, MIN, MAX, 5, 9_000, 0), 20_000);
        // At the boundary the sample is used.
        assert_eq!(adapt_threshold(20_000, MIN, MAX, 5, 9_000, 1_000), 30_000);
    }

    #[test]
    fn adaptive_state_skips_first_and_short_samples() {
        let mut heap = HeapState::new();
        heap.adaptive = true;
        heap.stress = false;
        heap.min_threshold = MIN;
        heap.max_threshold = MAX;
        heap.target_overhead_percent = 5;
        heap.threshold = 20_000;

        let start = Instant::now();
        heap.record_collection_timing(2_000, start);
        // The first sample only starts the clock.
        assert_eq!(heap.threshold, 20_000);
        assert_eq!(heap.adaptive_samples, 0);
        // Less than 1 ms since the last collection: no sample is taken.
        heap.record_collection_timing(2_000, start + Duration::from_micros(500));
        assert_eq!(heap.threshold, 20_000);
        assert_eq!(heap.adaptive_samples, 0);
        // 20% overhead over the interval: clamped 1.5× step up.
        heap.record_collection_timing(2_000, start + Duration::from_millis(10));
        assert_eq!(heap.adaptive_samples, 1);
        assert_eq!(heap.threshold, 30_000);
        // A pinned/fixed controller leaves the adapted value alone.
        heap.adaptive = false;
        heap.record_collection_timing(10_000, start + Duration::from_millis(20));
        assert_eq!(heap.adaptive_samples, 1);
        assert_eq!(heap.threshold, 30_000);
    }

    #[test]
    fn external_growth_asks_for_a_safepoint_before_it_collects() {
        let mut heap = HeapState::new();
        heap.stress = false;
        let held = super::super::external::bytes();
        heap.last_collection_external_bytes = held;
        heap.refresh_external_limit();
        assert!(!heap.collection_due());
        super::super::external::add(EXTERNAL_TRIGGER_BYTES * 2);
        assert!(!heap.collection_due());
        assert!(EXTERNAL_PRESSURE.load(Ordering::Relaxed));
        assert!(!heap.collection_due());
        super::super::external::add(EXTERNAL_TRIGGER_BYTES * 2);
        assert!(heap.collection_due());
        super::super::external::remove(EXTERNAL_TRIGGER_BYTES * 4);
        heap.refresh_external_limit();
        assert!(!EXTERNAL_PRESSURE.load(Ordering::Relaxed));
        assert!(!heap.collection_due());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn thread_stack_bounds_leave_out_thread_local_storage() {
        thread_local! {
            static SLOT: Cell<usize> = const { Cell::new(0) };
        }
        std::thread::spawn(|| {
            let marker = 0usize;
            let here = (&raw const marker) as usize;
            let slot = SLOT.with(|slot| slot as *const Cell<usize> as usize);
            let (low, high) = super::native_stack_bounds().expect("stack bounds");
            assert!(low < here && here < high);
            assert!(!(low..high).contains(&slot));
        })
        .join()
        .expect("probe thread");
    }

    /// Every byte of the initialised TLS image is copied for each new thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn thread_local_tables_start_as_zero_pages() {
        unsafe extern "C" fn image_size(
            info: *mut libc::dl_phdr_info,
            _size: usize,
            total: *mut libc::c_void,
        ) -> libc::c_int {
            // SAFETY: the loader passes a live descriptor with `dlpi_phnum`
            // headers, and `total` is the `usize` below.
            unsafe {
                let info = &*info;
                let headers =
                    std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum));
                *total.cast::<usize>() = headers
                    .iter()
                    .filter(|header| header.p_type == libc::PT_TLS)
                    .map(|header| header.p_filesz as usize)
                    .sum();
            }
            1
        }
        let mut bytes = 0usize;
        // SAFETY: as in `executable_tls_block`.
        unsafe { libc::dl_iterate_phdr(Some(image_size), (&raw mut bytes).cast()) };
        assert!(bytes < 64 * 1024, "{bytes} bytes are copied per thread");
    }

    #[test]
    fn collection_due_uses_the_current_threshold() {
        let mut heap = HeapState::new();
        heap.stress = false;
        heap.last_collection_objects = 0;
        heap.threshold = 3;
        for label in ["a", "b", "c"] {
            register_test_object(&mut heap, label);
        }
        assert!(!heap.collection_due());
        register_test_object(&mut heap, "d");
        assert!(heap.collection_due());
        // The controller raised the threshold: the same registry is fine now.
        heap.threshold = 10;
        assert!(!heap.collection_due());
    }
}
