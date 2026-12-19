//! Precise shadow-stack roots (P2-06/P2-07).
//!
//! Generated code no longer relies on conservative stack scanning for its
//! locals. Before a function touches the heap it registers the slots that hold
//! its live tagged values:
//!
//! * [`frame_push`]/[`frame_pop`] bracket one function frame. The whole slot
//!   array is filled with tagged `None` first, so a collection between the
//!   push and the first store can never see an uninitialised word. A frame
//!   can shrink the scanned prefix with [`frame_used`].
//! * [`scope_push`]/[`scope_pop`] bracket a caller-owned array (`argv`,
//!   packed call arguments, a stack buffer) whose values the ABI passes in.
//!
//! The mutator fast path is a pair of thread-local vectors; it allocates no
//! Hydro objects and never takes the heap lock. A frame or range is therefore
//! always registered on the thread that owns the referenced slots, and is
//! only ever popped on that thread.
//!
//! # Collecting
//!
//! A collection cannot walk another thread's thread-local vectors, so the
//! mutator copies them into a process-wide registry at a safepoint with
//! [`publish_current`]. [`snapshot_all`] hands the collector one consistent
//! copy, keyed by a per-thread token; [`snapshot_current`] serves the
//! single-threaded (thread-local heap) collector. Publishing allocates only
//! Rust-side vectors and is safe while the publishing thread is parked: the
//! collector must still only dereference a snapshot's slots while the owning
//! thread is stopped (the module cannot enforce that; the collector's
//! stop-the-world protocol does).
//!
//! # Fiber switches
//!
//! A fiber maintains two independent root sets: its own and the resumer's
//! (see the fiber module). [`switch_to`] only writes a TLS pointer to the
//! fiber's own set and [`switch_back`] restores the resumer; no descriptor is
//! moved. The sets stay in their owning contexts and are exposed through
//! [`SavedRoots::frames`]/[`SavedRoots::ranges`] so the collector can mark
//! them while the other context runs.
//!
//! # Token discipline
//!
//! Every push returns a token from a per-thread monotonic counter (`0` is
//! never a valid token). Pops and updates must be strictly LIFO; a mismatch
//! is a `debug_assert!` failure, and in release the call is ignored so a
//! malformed token can never corrupt the registry or the collector's view.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

/// One registered shadow frame.
///
/// * `base .. base + capacity` is the caller's slot array; [`frame_push`]
///   initialises every slot to tagged `None`.
/// * `used` is the scanned prefix (`used <= capacity`); [`frame_used`] may
///   narrow it while the frame is live and widen it again within the
///   reservation.
/// * `low`/`high` are the half-open byte range of the slot array
///   (`low = base as usize`, `high = low + capacity * 8`). They let the
///   collector and debuggers validate a frame without recomputing the extent.
/// * `sp`/`stack_high` are the half-open byte range of the owning generated
///   function's native stack frame, recorded by [`frame_push_sp`]. `sp == 0`
///   marks a Rust-side frame (interpreter, tests) with no native extent: its
///   stack bytes stay conservatively scanned.
#[derive(Clone, Copy, Debug)]
pub struct RootFrame {
    /// First slot. Valid for `capacity` `i64`s until the matching pop.
    pub base: *mut i64,
    /// Number of slots reserved (and `None`-filled) by the push.
    pub capacity: usize,
    /// Number of slots the collector must scan; always `<= capacity`.
    pub used: usize,
    /// `base` as a byte address.
    pub low: usize,
    /// One past the last slot byte (`low + capacity * 8`).
    pub high: usize,
    /// Bottom of the generated function's native stack frame, or `0` when the
    /// push came from Rust code that owns no generated frame (see
    /// [`frame_push_sp`]).
    pub sp: usize,
    /// One past the generated function's native stack frame (the caller's
    /// stack pointer at the call that entered it), or `0` when unknown.
    pub stack_high: usize,
    /// Push token validated by [`frame_pop`]/[`frame_resize`]/[`frame_used`].
    token: usize,
}

/// One registered array of tagged values owned by the caller (`argv`, a
/// packed argument buffer, a stack array).
///
/// Unlike a [`RootFrame`], the values are already initialised when the range
/// is pushed, so they are neither filled nor truncated.
#[derive(Clone, Copy, Debug)]
pub struct RootRange {
    /// First live value; valid for `count` `i64`s until the matching pop.
    pub base: *const i64,
    /// Number of values in the array.
    pub count: usize,
    /// Push token validated by [`scope_pop`].
    token: usize,
}

/// The active root set of one thread, in push order.
///
/// Produced by [`snapshot_current`]/[`publish_current`] and owned by
/// [`SavedRoots`]; a snapshot is a descriptor copy, not a copy of the values.
#[derive(Clone, Debug, Default)]
pub struct PublishedRoots {
    frames: Vec<RootFrame>,
    ranges: Vec<RootRange>,
    /// Tagged handles of the fibers executing on the owning thread when the
    /// set was captured (see [`crate::fiber::running_fiber_roots`]).
    ///
    /// A running fiber is reached only through raw pointers and native
    /// locals; its handle is not a slot anywhere, so it travels with the root
    /// set instead of being discovered by scanning memory.
    handles: Vec<i64>,
}

// SAFETY: a snapshot contains descriptors — raw addresses of shadow slots
// owned by one mutator thread — plus plain lengths. Moving the descriptors to
// the collector's thread does not move the slots. The collector contract
// guarantees that the referenced memory stays live and is only dereferenced
// while the owning thread is parked, exactly like the existing conservative
// root snapshot.
unsafe impl Send for PublishedRoots {}

/// A thread's frame/range set detached for a context switch.
///
/// Unlike [`PublishedRoots`], a `SavedRoots` also carries the per-entry push
/// tokens: installing it restores the exact LIFO order, so the frames of the
/// suspended context can be popped with their original tokens when it
/// resumes. `Drop`/`clear` only drop the descriptors; no slot is ever
/// dereferenced or scanned.
#[derive(Debug, Default)]
pub struct SavedRoots {
    frames: Vec<RootFrame>,
    ranges: Vec<RootRange>,
    /// Per-context monotonic push serial; `0` means "never pushed".
    next_token: usize,
}

impl SavedRoots {
    const fn new() -> SavedRoots {
        SavedRoots {
            frames: Vec::new(),
            ranges: Vec::new(),
            next_token: 0,
        }
    }

    #[inline(always)]
    fn fresh_token(&mut self) -> usize {
        // `usize` wrap is unreachable in practice; skipping `0` keeps the
        // "invalid token" sentinel unambiguous.
        let next = self.next_token.wrapping_add(1);
        let token = if next == 0 { 1 } else { next };
        self.next_token = token;
        token
    }

    /// Writes one frame descriptor into the reserved slot.
    #[inline(always)]
    fn push_frame_desc(
        &mut self,
        base: *mut i64,
        capacity: usize,
        sp: usize,
        stack_high: usize,
    ) -> usize {
        if sp != 0 {
            // Generated frames are pushed in call order on one native stack
            // (a fiber's frames use that fiber's own saved root set), so each
            // stamped frame lies strictly below the previous one.
            debug_assert!(
                self.frames
                    .iter()
                    .rev()
                    .find(|frame| frame.sp != 0)
                    .is_none_or(|frame| sp < frame.sp),
                "hydro_gc_frame_push_sp: generated frame at {sp:#x} does not \
                 nest below the previous generated frame"
            );
        }
        let token = self.fresh_token();
        debug_assert_ne!(token, 0);
        let frames = &mut self.frames;
        let len = frames.len();
        if len == frames.capacity() {
            reserve_one_frame(frames);
        }
        // SAFETY: capacity was checked above (growing through an out-of-line
        // cold helper only when full); every field is written before the
        // length publishes the descriptor, and `RootFrame` is `Copy` with no
        // drop glue.
        unsafe {
            let frame = frames.as_mut_ptr().add(len);
            let low = base as usize;
            let high = low + capacity * std::mem::size_of::<i64>();
            std::ptr::addr_of_mut!((*frame).base).write(base);
            std::ptr::addr_of_mut!((*frame).capacity).write(capacity);
            std::ptr::addr_of_mut!((*frame).used).write(capacity);
            std::ptr::addr_of_mut!((*frame).low).write(low);
            std::ptr::addr_of_mut!((*frame).high).write(high);
            std::ptr::addr_of_mut!((*frame).sp).write(sp);
            std::ptr::addr_of_mut!((*frame).stack_high).write(stack_high);
            std::ptr::addr_of_mut!((*frame).token).write(token);
            frames.set_len(len + 1);
        }
        token
    }

    /// Removes the innermost frame descriptor when its token matches.
    #[inline(always)]
    fn pop_frame_desc(&mut self, token: usize) {
        let len = self.frames.len();
        if len != 0 {
            // SAFETY: `len != 0`, so the last element exists and is
            // initialised; `RootFrame` is `Copy` and has no drop glue.
            let top = unsafe { &*self.frames.as_ptr().add(len - 1) };
            if top.token == token {
                // SAFETY: shortening a `Copy` element vector drops no entry.
                unsafe { self.frames.set_len(len - 1) };
                return;
            }
        }
        debug_assert!(
            false,
            "hydro_gc_frame_pop: token {token} is not the innermost frame"
        );
    }

    /// Writes one scope-range descriptor into the reserved slot.
    #[inline(always)]
    fn push_range_desc(&mut self, base: *const i64, count: usize) -> usize {
        let token = self.fresh_token();
        debug_assert_ne!(token, 0);
        let ranges = &mut self.ranges;
        let len = ranges.len();
        if len == ranges.capacity() {
            reserve_one_range(ranges);
        }
        // SAFETY: capacity was checked above (growing through an out-of-line
        // cold helper only when full); every field is written before the
        // length publishes the descriptor, and `RootRange` is `Copy` with no
        // drop glue.
        unsafe {
            let range = ranges.as_mut_ptr().add(len);
            std::ptr::addr_of_mut!((*range).base).write(base);
            std::ptr::addr_of_mut!((*range).count).write(count);
            std::ptr::addr_of_mut!((*range).token).write(token);
            ranges.set_len(len + 1);
        }
        token
    }

    /// Removes the innermost scope range when its token matches.
    #[inline(always)]
    fn pop_range_desc(&mut self, token: usize) {
        let len = self.ranges.len();
        if len != 0 {
            // SAFETY: `len != 0`, so the last element exists and is
            // initialised; `RootRange` is `Copy` and has no drop glue.
            let top = unsafe { &*self.ranges.as_ptr().add(len - 1) };
            if top.token == token {
                // SAFETY: shortening a `Copy` element vector drops no entry.
                unsafe { self.ranges.set_len(len - 1) };
                return;
            }
        }
        debug_assert!(
            false,
            "hydro_gc_scope_pop: token {token} is not the innermost scope"
        );
    }
}

/// Grows a full frame descriptor vector on the out-of-line push path.
#[cold]
#[inline(never)]
fn reserve_one_frame(frames: &mut Vec<RootFrame>) {
    frames.reserve(1);
}

/// Grows a full scope range descriptor vector on the out-of-line push path.
#[cold]
#[inline(never)]
fn reserve_one_range(ranges: &mut Vec<RootRange>) {
    ranges.reserve(1);
}

/// Frees the main-context root set when its owning thread exits.
struct RootGuard(Cell<*mut SavedRoots>);

impl Drop for RootGuard {
    fn drop(&mut self) {
        let main = self.0.replace(std::ptr::null_mut());
        // A later TLS destructor must not observe the freed set; resetting the
        // selectors makes any such access fail like a destroyed thread-local.
        ROOTS_CURRENT.with(|slot| slot.set(std::ptr::null_mut::<SavedRoots>()));
        ROOTS_MAIN.with(|slot| slot.set(std::ptr::null_mut::<SavedRoots>()));
        if !main.is_null() {
            // SAFETY: `init_main_roots` allocated this Box for this thread and
            // no root-set pointer survives the thread that owns it.
            drop(unsafe { Box::from_raw(main) });
        }
    }
}

// The active root set is a raw pointer to the selected `SavedRoots`, so the
// hot path needs one drop-free TLS load and no separate active-context branch.
// `ROOTS_MAIN` keeps the main-context set for `thread_roots_ptr` and for
// restoring it after a fiber switch; `ROOTS_GUARD` is touched once on first
// allocation so the thread exit destructor frees the main set.
thread_local! {
    static ROOTS_CURRENT: Cell<*mut SavedRoots> =
        const { Cell::new(std::ptr::null_mut::<SavedRoots>()) };
    static ROOTS_MAIN: Cell<*mut SavedRoots> =
        const { Cell::new(std::ptr::null_mut::<SavedRoots>()) };
}
// The drop guard lives in its own block so ROOTS_CURRENT/ROOTS_MAIN stay
// drop-free plain TLS cells (direct local-exec offsets on the hot switches).
thread_local! {
    static ROOTS_GUARD: RootGuard =
        const { RootGuard(Cell::new(std::ptr::null_mut::<SavedRoots>())) };
}

/// Allocates this thread's main root set on first use and publishes it in the
/// active-set and main-set TLS cells.
#[cold]
#[inline(never)]
fn init_main_roots(slot: &Cell<*mut SavedRoots>) -> *mut SavedRoots {
    let main = Box::into_raw(Box::new(SavedRoots::new()));
    ROOTS_GUARD.with(|guard| guard.0.set(main));
    ROOTS_MAIN.with(|main_slot| main_slot.set(main));
    slot.set(main);
    main
}

#[inline(always)]
fn with_active<R>(f: impl FnOnce(&mut SavedRoots) -> R) -> R {
    ROOTS_CURRENT.with(|slot| {
        let mut roots = slot.get();
        if roots.is_null() {
            roots = init_main_roots(slot);
        }
        // SAFETY: every access to the active root set is made by the owning
        // thread through this function, one at a time (the push/pop fast path
        // follows single-thread LIFO mutator discipline), and no closure
        // passed here re-enters `with_active`. The pointer names the
        // main-context set (Box-owned until thread exit) or the `saved_roots`
        // field of a live fiber Box, whose owner keeps it alive until
        // `switch_back` restores the caller. The collector only dereferences
        // published copies or a parked snapshot, never this set while the
        // mutator runs.
        f(unsafe { &mut *roots })
    })
}

/// Selects `saved` as the active root set and returns the previous selection.
///
/// This is the entire root half of a fiber context switch: one TLS write, no
/// vector moves. The raw previous pointer is restored by [`switch_back`];
/// when switching out of the thread's main context it is the main set's
/// pointer (never null), so both restore paths avoid another TLS lookup.
#[inline(always)]
pub(crate) fn switch_to(saved: &mut SavedRoots) -> *mut SavedRoots {
    ROOTS_CURRENT.with(|slot| {
        let mut current = slot.get();
        if current.is_null() {
            current = init_main_roots(slot);
        }
        slot.set(saved as *mut SavedRoots);
        current
    })
}

/// Cold defensive path for [`switch_back`] with a null previous selection.
#[cold]
#[inline(never)]
fn switch_back_main(slot: &Cell<*mut SavedRoots>) {
    let main = ROOTS_MAIN.with(Cell::get);
    if main.is_null() {
        init_main_roots(slot);
    } else {
        slot.set(main);
    }
}

/// Restores the active root set selected before [`switch_to`].
///
/// # Safety
///
/// `previous` must be null or a pointer returned by [`switch_to`] whose owner
/// is still alive.
#[inline(always)]
pub(crate) fn switch_back(previous: *mut SavedRoots) {
    ROOTS_CURRENT.with(|slot| {
        if previous.is_null() {
            switch_back_main(slot);
        } else {
            slot.set(previous);
        }
    });
}

/// Restores a caller root set already known to be non-null (the pointer
/// returned by [`switch_to`] after its first initialization).
#[inline(always)]
pub(crate) fn switch_back_non_null(previous: *mut SavedRoots) {
    ROOTS_CURRENT.with(|slot| slot.set(previous));
}

/// Installs `saved` as the active root set and returns the previous one,
/// which the caller guarantees is already initialized (non-null).
#[inline(always)]
pub(crate) fn switch_to_non_null(saved: &mut SavedRoots) -> *mut SavedRoots {
    ROOTS_CURRENT.with(|slot| {
        let current = slot.get();
        slot.set(saved as *mut SavedRoots);
        current
    })
}

/// Returns the invoking thread's own root set.
///
/// While a fiber runs, [`switch_to`] selects the fiber's set and the caller's
/// set is inactive. When the resumer was the thread's main context, its set is
/// the thread-local main root set and there is no saved pointer to it, so the
/// collector reaches it through this accessor instead. The address is stable
/// for the lifetime of the thread.
pub(crate) fn thread_roots_ptr() -> *mut SavedRoots {
    let main = ROOTS_MAIN.with(Cell::get);
    if !main.is_null() {
        return main;
    }
    ROOTS_CURRENT.with(|slot| {
        debug_assert!(slot.get().is_null());
        init_main_roots(slot)
    })
}

/// Source of the per-thread registry keys.
///
/// A thread token is unique for the lifetime of the OS thread and independent
/// of the Python-visible thread id (which every never-spawned thread claims as
/// `1`).
static NEXT_THREAD_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static THREAD_TOKEN: Cell<u64> = const { Cell::new(0) };
}

/// Returns the calling thread's registry token, allocating it on first use.
pub fn current_thread_token() -> u64 {
    THREAD_TOKEN.with(|cell| {
        let mut token = cell.get();
        if token == 0 {
            token = NEXT_THREAD_TOKEN.fetch_add(1, Ordering::Relaxed);
            cell.set(token);
        }
        token
    })
}

/// Published copy of every thread's active root set.
static PUBLISHED: LazyLock<Mutex<HashMap<u64, PublishedRoots>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_published() -> MutexGuard<'static, HashMap<u64, PublishedRoots>> {
    PUBLISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Registers a shadow frame covering `capacity` slots at `base` and returns
/// its token.
///
/// Every slot is first overwritten with tagged `None`, so the frame is safe
/// to scan from the moment it is visible to the collector. The capacity must
/// cover all locals, temporaries and return-value slots of the frame; the
/// scanned prefix can later be narrowed with [`frame_used`].
///
/// This is the Rust-side entry point: it records no native stack extent, so
/// the conservatively scanned stack around the caller is unchanged. Generated
/// code uses [`frame_push_sp`].
///
/// Allocates no Hydro objects and takes no heap lock.
#[inline]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: generated code owns `base..base+capacity` slots.
pub fn frame_push(base: *mut i64, capacity: usize) -> usize {
    push_frame_filled(base, capacity, 0, 0)
}

/// Registers a shadow frame plus the exact native stack extent of the
/// generated function that owns its slots.
///
/// `sp` is the generated function's lowered stack pointer and `stack_high`
/// the caller's stack pointer at the call that entered it, so `sp..stack_high`
/// is exactly the generated frame and its call linkage. The collector skips
/// that range in its conservative scan; the frame's live values are already
/// rooted precisely, while its spill slots may retain tagged temporaries the
/// shadow frame has forgotten. `sp == 0` disables the extent (Rust-side
/// frame).
///
/// # Panics
///
/// Debug builds assert that a non-zero extent is well formed (`sp != 0`,
/// `stack_high > sp`) and that stamped generated frames are pushed strictly
/// down the same native stack.
#[inline]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: generated code owns `base..base+capacity` slots.
pub fn frame_push_sp(base: *mut i64, capacity: usize, sp: usize, stack_high: usize) -> usize {
    let (sp, stack_high) = normalize_extent(sp, stack_high);
    push_frame_filled(base, capacity, sp, stack_high)
}

/// Registers a shadow frame plus native stack extent whose slots the caller
/// has already initialised, without overwriting them with tagged `None`.
///
/// Used by fused generated-code frame entry: the generated function stores
/// its parameters (and `None` for its remaining slots) before calling, so a
/// collection triggered by the activation's trace `call` event or a recursion
/// error cannot observe uninitialised slots and must not have them cleared.
/// Extent validation, token allocation and descriptor registration are
/// identical to [`frame_push_sp`].
#[inline(always)]
pub fn frame_push_sp_prefilled(
    base: *mut i64,
    capacity: usize,
    sp: usize,
    stack_high: usize,
) -> usize {
    let (sp, stack_high) = normalize_extent(sp, stack_high);
    push_frame_prefilled(base, capacity, sp, stack_high)
}

/// Validates a generated frame extent, replacing a malformed one with the
/// disabled `(0, 0)` extent so a scan never dereferences it.
#[inline(always)]
fn normalize_extent(sp: usize, stack_high: usize) -> (usize, usize) {
    if sp == 0 || stack_high <= sp {
        invalid_extent(sp, stack_high)
    } else {
        (sp, stack_high)
    }
}

/// Cold validation-failure path: debug builds assert, release disables the
/// malformed extent so a scan can never dereference it.
#[cold]
#[inline(never)]
fn invalid_extent(sp: usize, stack_high: usize) -> (usize, usize) {
    debug_assert!(
        false,
        "hydro_gc_frame_push_sp: invalid frame extent {sp:#x}..{stack_high:#x}"
    );
    (0, 0)
}

/// Hot prefilled frame registration path (no slot filling).
#[inline(always)]
fn push_frame_prefilled(base: *mut i64, capacity: usize, sp: usize, stack_high: usize) -> usize {
    debug_assert!(
        !base.is_null() || capacity == 0,
        "hydro_gc_frame_push: NULL slot array for a non-empty frame"
    );
    if base.is_null() {
        return push_frame_null(base, capacity, sp, stack_high);
    }
    with_active(|roots| roots.push_frame_desc(base, capacity, sp, stack_high))
}

/// Filling frame registration path for Rust-side callers.
#[inline]
fn push_frame_filled(base: *mut i64, capacity: usize, sp: usize, stack_high: usize) -> usize {
    debug_assert!(
        !base.is_null() || capacity == 0,
        "hydro_gc_frame_push: NULL slot array for a non-empty frame"
    );
    if base.is_null() {
        return push_frame_null(base, capacity, sp, stack_high);
    }
    if capacity != 0 {
        // SAFETY: the codegen contract passes a live writable array of
        // exactly `capacity` tagged slots; it is filled before registration.
        unsafe {
            std::slice::from_raw_parts_mut(base, capacity).fill(crate::value::NONE);
        }
    }
    with_active(|roots| roots.push_frame_desc(base, capacity, sp, stack_high))
}

/// Cold NULL-base path: a non-empty frame is rejected, while the legal empty
/// `(NULL, 0)` frame is still registered.
#[cold]
#[inline(never)]
fn push_frame_null(base: *mut i64, capacity: usize, sp: usize, stack_high: usize) -> usize {
    if capacity != 0 {
        return 0;
    }
    with_active(|roots| roots.push_frame_desc(base, capacity, sp, stack_high))
}

/// Unregisters the innermost frame.
///
/// `token` must be the token returned by the matching [`frame_push`]; any
/// other value trips a debug assertion and is ignored in release builds.
#[inline(always)]
pub fn frame_pop(token: usize) {
    with_active(|roots| roots.pop_frame_desc(token));
}

/// Replaces the storage and capacity of the frame identified by `token`.
///
/// Used when a shadow-root vector grows: the old buffer stays published while
/// the larger buffer is allocated and copied, then this atomic resize switches
/// the frame to it. Allocating after [`frame_pop`] would leave the copied
/// values unrooted during the allocator's collection.
pub fn frame_resize(token: usize, base: *mut i64, capacity: usize) {
    with_active(|roots| match roots.frames.last_mut() {
        Some(frame) if frame.token == token => {
            frame.base = base;
            frame.capacity = capacity;
            frame.used = frame.used.min(capacity);
            frame.low = base as usize;
            frame.high = base as usize + capacity * std::mem::size_of::<i64>();
        }
        _ => debug_assert!(
            false,
            "hydro_gc_frame_resize: token {token} is not the innermost frame"
        ),
    });
}

/// Sets the scanned prefix of the frame identified by `token`.
///
/// The prefix may be narrowed so a temporary that is dead for the rest of the
/// frame stops retaining garbage, and widened again within the reservation.
/// `used` is clamped to the frame's capacity; the frame must still be the
/// innermost one.
pub fn frame_used(token: usize, used: usize) {
    with_active(|roots| match roots.frames.last_mut() {
        Some(frame) if frame.token == token => {
            debug_assert!(
                used <= frame.capacity,
                "hydro_gc_frame_used: {used} exceeds capacity {}",
                frame.capacity
            );
            frame.used = used.min(frame.capacity);
        }
        _ => debug_assert!(
            false,
            "hydro_gc_frame_used: token {token} is not the innermost frame"
        ),
    });
}

/// Registers an already initialised array of `count` tagged values and
/// returns its token.
///
/// Used for `argv`/argument buffers, where the ABI receives a pointer to a
/// caller-owned array instead of a compiled frame. Allocates no Hydro objects
/// and takes no heap lock.
#[inline(always)]
pub fn scope_push(base: *const i64, count: usize) -> usize {
    debug_assert!(
        !base.is_null() || count == 0,
        "hydro_gc_scope_push: NULL value array for a non-empty range"
    );
    if base.is_null() && count != 0 {
        return 0;
    }
    with_active(|roots| roots.push_range_desc(base, count))
}

/// Unregisters the innermost scope range; LIFO, like [`frame_pop`].
#[inline(always)]
pub fn scope_pop(token: usize) {
    with_active(|roots| roots.pop_range_desc(token));
}

/// Copies the calling thread's active roots into the process-wide registry.
///
/// Called at a safepoint before parking, so the collector sees the exact
/// roots of the stopped thread. Replaces any earlier publication of this
/// thread. Allocates only Rust vectors; takes no Hydro heap lock and no fiber
/// lock, and is safe while the thread is parked.
pub fn publish_current() {
    let mut published = with_active(|roots| PublishedRoots {
        frames: roots.frames.clone(),
        ranges: roots.ranges.clone(),
        handles: Vec::new(),
    });
    append_running_fiber_roots(&mut published);
    let token = current_thread_token();
    lock_published().insert(token, published);
}

/// Returns a consistent copy of every published root set, keyed by thread
/// token and sorted by token.
///
/// The collector takes this once per collection after stopping the world.
pub fn snapshot_all() -> Vec<(u64, PublishedRoots)> {
    let registry = lock_published();
    let mut snapshots: Vec<(u64, PublishedRoots)> = registry
        .iter()
        .map(|(&token, roots)| (token, roots.clone()))
        .collect();
    snapshots.sort_unstable_by_key(|(token, _)| *token);
    snapshots
}

/// Returns the last published snapshot of `token`, if any.
pub fn snapshot_thread(token: u64) -> Option<PublishedRoots> {
    lock_published().get(&token).cloned()
}

/// Returns a copy of the calling thread's currently active roots.
///
/// Used by the local-heap collector, which runs on the mutator thread and
/// therefore needs no publication.
pub fn snapshot_current() -> PublishedRoots {
    let mut snapshot = with_active(|roots| PublishedRoots {
        frames: roots.frames.clone(),
        ranges: roots.ranges.clone(),
        handles: Vec::new(),
    });
    append_running_fiber_roots(&mut snapshot);
    snapshot
}

/// Appends the root sets a running fiber chain parked on the resumer side,
/// plus the tagged handles of those fibers.
///
/// While a fiber runs, its resumer's precise frames/ranges are inactive but
/// live, and the fiber object itself is normally reachable *only* from them
/// (the resumer's frame holds the generator it is driving): a cycle the
/// collector cannot enter from the fiber's own root set. Marking both keeps
/// the fiber's cell — and the native stack it is executing on — alive for the
/// whole resume, including under strict precise scanning.
fn append_running_fiber_roots(published: &mut PublishedRoots) {
    let (sets, handles) = crate::fiber::running_fiber_roots();
    for set in sets {
        // SAFETY: `running_fiber_roots` returns the resumer root sets of the
        // fibers executing on this thread right now. Each set lives in the
        // suspended resumer context (an outer fiber's `saved_roots` or this
        // thread's main root set) and stays valid until the innermost resume
        // returns, which cannot happen while the collector runs on this
        // thread or while the thread stays parked.
        let set: &SavedRoots = unsafe { &*set };
        published.frames.extend_from_slice(&set.frames);
        published.ranges.extend_from_slice(&set.ranges);
    }
    published.handles.extend_from_slice(&handles);
}

/// Drops this thread's active roots and its published snapshot.
///
/// Called when a thread exits or after a `fork`, where the child no longer
/// matches the forked address space.
pub fn clear_current() {
    let roots = ROOTS_CURRENT.with(Cell::get);
    if !roots.is_null() {
        // SAFETY: the pointer names this thread's active root set (main Box or
        // live fiber set); an empty unallocated main set needs no clearing.
        let roots = unsafe { &mut *roots };
        roots.frames.clear();
        roots.ranges.clear();
        roots.next_token = 0;
    }
    let token = current_thread_token();
    lock_published().remove(&token);
}

/// Removes the published snapshot of another (exited) thread.
pub fn clear_thread(token: u64) {
    lock_published().remove(&token);
}

/// Detaches the calling thread's active roots for a fiber context switch.
///
/// The returned set can be installed again with [`install`]; the registry
/// keeps the caller's publication untouched (the collector publishes anew
/// when the context reaches a safepoint).
pub fn take_current() -> SavedRoots {
    with_active(|roots| SavedRoots {
        frames: std::mem::take(&mut roots.frames),
        ranges: std::mem::take(&mut roots.ranges),
        next_token: roots.next_token,
    })
}

/// Installs `saved` as the calling thread's active root set and returns the
/// previously active set.
///
/// The tokens saved with `saved` are restored verbatim, so the context can
/// keep popping its frames with the tokens it already holds (the thread's
/// token counter stays monotonic and is *not* rolled back).
pub fn install(saved: SavedRoots) -> SavedRoots {
    let SavedRoots {
        frames,
        ranges,
        next_token,
    } = saved;
    with_active(|roots| {
        let previous = SavedRoots {
            frames: std::mem::replace(&mut roots.frames, frames),
            ranges: std::mem::replace(&mut roots.ranges, ranges),
            next_token: std::mem::replace(&mut roots.next_token, next_token),
        };
        debug_assert!(roots.frames.iter().all(|frame| frame.token != 0));
        debug_assert!(roots.ranges.iter().all(|range| range.token != 0));
        previous
    })
}

/// Marks every live value of `frames` and `ranges` through `mark`.
///
/// Only the `used` prefix of each frame is scanned. The caller guarantees
/// that the referenced slots are still live (the owning thread is parked or
/// the context is suspended); `mark` performs the tagged-value validation.
pub fn mark_precise(frames: &[RootFrame], ranges: &[RootRange], mut mark: impl FnMut(i64)) {
    for frame in frames {
        let used = frame.used.min(frame.capacity);
        for index in 0..used {
            // SAFETY: `frame_push` registered `capacity` initialised slots at
            // `base`; `used <= capacity` and a frame is popped only after it
            // stops being scanned.
            mark(unsafe { *frame.base.add(index) });
        }
    }
    for range in ranges {
        for index in 0..range.count {
            // SAFETY: the caller registered a live array of `count` values.
            mark(unsafe { *range.base.add(index) });
        }
    }
}

impl PublishedRoots {
    /// Registered frames, outermost first.
    pub fn frames(&self) -> &[RootFrame] {
        &self.frames
    }

    /// Registered scope ranges, in push order.
    pub fn ranges(&self) -> &[RootRange] {
        &self.ranges
    }

    /// Tagged handles of the fibers that were executing on the owning thread
    /// when the set was captured.
    pub fn handles(&self) -> &[i64] {
        &self.handles
    }

    /// Whether the owning thread has no roots at all.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty() && self.ranges.is_empty() && self.handles.is_empty()
    }

    /// Marks all live values through `mark`; see [`mark_precise`].
    pub fn mark(&self, mut mark: impl FnMut(i64)) {
        mark_precise(&self.frames, &self.ranges, &mut mark);
        for &handle in &self.handles {
            mark(handle);
        }
    }
}

impl SavedRoots {
    /// Registered frames, outermost first.
    pub fn frames(&self) -> &[RootFrame] {
        &self.frames
    }

    /// Registered scope ranges, in push order.
    pub fn ranges(&self) -> &[RootRange] {
        &self.ranges
    }

    /// Whether the saved context has no roots at all.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty() && self.ranges.is_empty()
    }

    /// Marks all live values through `mark`; see [`mark_precise`].
    pub fn mark(&self, mark: impl FnMut(i64)) {
        mark_precise(&self.frames, &self.ranges, mark);
    }

    /// Drops the descriptors without touching any referenced slot.
    pub fn clear(&mut self) {
        self.frames.clear();
        self.ranges.clear();
        // Keep the vectors' capacity: a fiber reuses them across resumes.
    }
}
