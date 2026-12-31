//! Stackful fibers backing lazy generators and coroutines.
//!
//! A [`FiberState`] owns a private 128 KiB stack and a register-switch
//! context. On x86_64 the switch is a minimal callee-saved-register context
//! switch (`ret`-based, no syscalls); other architectures fall back to libc
//! `ucontext`. `resume` switches from the caller to the fiber; `hydro_yield`
//! and every other suspension point switch back. Nothing runs when a fiber is
//! created: the generated `__hydro_wrap_N` trampoline is entered on the first
//! resume, which makes generators lazy and makes calling an `async def`
//! function create a coroutine object without running its body.
//!
//! # GC interaction
//!
//! While a fiber runs, the thread's stack pointer lives on the fiber stack, so
//! [`crate::heap::push_stack_bounds`] redirects the collector's stack bounds
//! to the fiber range.
//!
//! The fiber stack, `ctx` and `caller_ctx` live for the whole object
//! lifetime and are registered as conservative root ranges exactly once in
//! [`FiberState::new`]; `Drop` unregisters them. The contexts contain the
//! callee-saved register words, which may hold tagged values while a fiber is
//! suspended. Scanning a running fiber's stack is conservative but safe, so a
//! resume performs no registry work at all.
//!
//! The *native* caller frames of a resume (the only suspended side that is
//! not on a fiber stack) are published through
//! [`crate::heap::set_aux_stack`] for the duration of the outermost resume.
//! The published range starts at the resume frame: everything below it is a
//! returned frame, and its stale tagged slots must not keep objects alive.
//!
//! Precise shadow-stack roots follow the switch: [`resume_raw`] detaches the
//! resumer's root set into [`FiberState::caller_roots_ptr`] and installs the
//! fiber's own set ([`FiberState::saved_roots`]); [`suspend_switch`] and
//! [`finish_switch`] do the reverse. Both sets stay inside the fiber object,
//! so the collector can still scan them (`FiberState::trace` marks them) while
//! the other context runs. The inactive resumer set is additionally appended
//! to every root snapshot together with the fiber's tagged handle
//! ([`running_fiber_roots`]): a running fiber is normally reachable *only*
//! from the resumer's frame, and a precise collection must not break that
//! cycle by reclaiming the cell whose native stack it is executing on.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::exc::{
    self, ATTRIBUTE_ERROR, MEMORY_ERROR, RECURSION_ERROR, RUNTIME_ERROR, STOP_ASYNC_ITERATION,
    STOP_ITERATION, TYPE_ERROR, VALUE_ERROR,
};
use crate::gc::roots::{self, SavedRoots};
use crate::value::{self, NONE};

// -------------------------------------------------------------------------
// Context switch
// -------------------------------------------------------------------------

/// Callee-saved register frame used by the x86_64 context switch.
///
/// Offsets are fixed by the assembly below: `rsp` at 0, then `rbx`, `rbp`,
/// `r12`, `r13`, `r14`, `r15` at 8, 16, 24, 32, 40 and 48.
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[allow(dead_code)] // fields are loaded/stored by the assembly only
struct Context {
    rsp: usize,
    rbx: usize,
    rbp: usize,
    r12: usize,
    r13: usize,
    r14: usize,
    r15: usize,
}

#[cfg(target_arch = "x86_64")]
const _: () = {
    assert!(std::mem::size_of::<Context>() == 56);
    assert!(std::mem::offset_of!(Context, rsp) == 0);
    assert!(std::mem::offset_of!(Context, rbx) == 8);
    assert!(std::mem::offset_of!(Context, rbp) == 16);
    assert!(std::mem::offset_of!(Context, r12) == 24);
    assert!(std::mem::offset_of!(Context, r13) == 32);
    assert!(std::mem::offset_of!(Context, r14) == 40);
    assert!(std::mem::offset_of!(Context, r15) == 48);
};

// `hydro_context_switch(from, to)` saves the SysV callee-saved registers and
// the stack pointer into `from` and resumes `to`.
//
// `call hydro_context_switch` pushes the continuation address, so the saved
// `rsp` points at it and `ret` in the target context resumes exactly where
// the corresponding call happened. Only callee-saved registers are touched:
// caller-saved registers are already spilled by the compiler around the
// call, and `mxcsr`/the x87 control word are never modified.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn hydro_context_switch(_from: *mut Context, _to: *const Context) {
    core::arch::naked_asm!(
        "mov [rdi + 0], rsp",
        "mov [rdi + 8], rbx",
        "mov [rdi + 16], rbp",
        "mov [rdi + 24], r12",
        "mov [rdi + 32], r13",
        "mov [rdi + 40], r14",
        "mov [rdi + 48], r15",
        "mov rsp, [rsi + 0]",
        "mov rbx, [rsi + 8]",
        "mov rbp, [rsi + 16]",
        "mov r12, [rsi + 24]",
        "mov r13, [rsi + 32]",
        "mov r14, [rsi + 40]",
        "mov r15, [rsi + 48]",
        // Not `ret`: the return address belongs to another call chain, so the
        // CPU's return predictor would miss on every switch.
        "pop rcx",
        "jmp rcx",
    );
}

/// Per-fiber context storage. On x86_64 an inline register frame; elsewhere
/// the boxed libc context (boxed because `getcontext` stores internal
/// pointers, e.g. the FPU state, into the structure itself).
#[cfg(target_arch = "x86_64")]
type ArchContext = Context;
#[cfg(not(target_arch = "x86_64"))]
type ArchContext = Box<libc::ucontext_t>;

/// Builds the initial and caller contexts for a fresh fiber stack.
#[cfg(target_arch = "x86_64")]
fn make_arch_contexts(stack: &AlignedStack) -> Option<(ArchContext, ArchContext)> {
    // A 16-byte-aligned word holds the entry address; `ret` pops it, leaving
    // `rsp % 16 == 8` at the trampoline, exactly as after a normal `call`.
    let top = stack.high() & !15;
    let slot = top - 16;
    let entry: extern "C" fn() = fiber_trampoline;
    // SAFETY: `slot` lies inside the freshly allocated fiber stack.
    unsafe { (slot as *mut usize).write(entry as usize) };
    Some((
        Context {
            rsp: slot,
            rbx: 0,
            rbp: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
        },
        Context {
            rsp: 0,
            rbx: 0,
            rbp: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
        },
    ))
}

#[cfg(not(target_arch = "x86_64"))]
fn make_arch_contexts(stack: &AlignedStack) -> Option<(ArchContext, ArchContext)> {
    // SAFETY: a zeroed `ucontext_t` is a valid starting point for
    // `getcontext`.
    let mut ctx = Box::new(unsafe { std::mem::zeroed::<libc::ucontext_t>() });
    // SAFETY: `ctx` is a valid, writable context at a stable address.
    if unsafe { libc::getcontext(&mut *ctx) } != 0 {
        return None;
    }
    ctx.uc_stack.ss_sp = stack.low() as *mut libc::c_void;
    ctx.uc_stack.ss_size = stack.len;
    ctx.uc_stack.ss_flags = 0;
    ctx.uc_link = std::ptr::null_mut();
    // SAFETY: the stack is installed and the trampoline reads the active
    // fiber from the thread-local set by `resume`.
    unsafe { libc::makecontext(&mut *ctx, fiber_trampoline, 0) };
    Some((
        ctx,
        Box::new(unsafe { std::mem::zeroed::<libc::ucontext_t>() }),
    ))
}

/// Saves the caller's continuation into `fiber.caller_ctx` and enters
/// `fiber.ctx`.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn switch_to_fiber(fiber: *mut FiberState) {
    // SAFETY: both contexts are live fields of `fiber`.
    unsafe {
        hydro_context_switch(
            std::ptr::addr_of_mut!((*fiber).caller_ctx),
            std::ptr::addr_of!((*fiber).ctx),
        );
    }
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn switch_to_fiber(fiber: *mut FiberState) {
    // SAFETY: both contexts are live fields of `fiber`.
    unsafe {
        libc::swapcontext(
            &mut *(*fiber).caller_ctx as *mut libc::ucontext_t,
            &*(*fiber).ctx as *const libc::ucontext_t,
        );
    }
}

/// Saves the fiber's continuation into `fiber.ctx` and resumes
/// `fiber.caller_ctx`.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn switch_from_fiber(fiber: *mut FiberState) {
    // SAFETY: both contexts are live fields of `fiber`.
    unsafe {
        hydro_context_switch(
            std::ptr::addr_of_mut!((*fiber).ctx),
            std::ptr::addr_of!((*fiber).caller_ctx),
        );
    }
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn switch_from_fiber(fiber: *mut FiberState) {
    // SAFETY: both contexts are live fields of `fiber`.
    unsafe {
        libc::swapcontext(
            &mut *(*fiber).ctx as *mut libc::ucontext_t,
            &*(*fiber).caller_ctx as *const libc::ucontext_t,
        );
    }
}

/// Byte ranges of the two contexts. The callee-saved register words may hold
/// tagged values while a fiber is suspended, so both ranges are conservative
/// GC roots for the fiber's whole lifetime.
#[cfg(target_arch = "x86_64")]
fn context_root_ranges(state: &FiberState) -> [(usize, usize); 2] {
    let ctx_lo = std::ptr::addr_of!(state.ctx) as usize;
    let caller_lo = std::ptr::addr_of!(state.caller_ctx) as usize;
    let size = std::mem::size_of::<Context>();
    [(ctx_lo, ctx_lo + size), (caller_lo, caller_lo + size)]
}

/// Zeroes a dead context so its register words cannot retain tagged values.
///
/// # Safety
///
/// The context must never be restored again.
unsafe fn clear_arch_context(context: &mut ArchContext) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: caller contract; `Context` is plain inline storage.
        unsafe {
            std::ptr::write_bytes(
                context as *mut ArchContext as *mut u8,
                0,
                std::mem::size_of::<ArchContext>(),
            );
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        // SAFETY: caller contract; the boxed `ucontext_t` is plain storage.
        unsafe {
            std::ptr::write_bytes(
                &mut **context as *mut libc::ucontext_t as *mut u8,
                0,
                std::mem::size_of::<libc::ucontext_t>(),
            );
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn context_root_ranges(state: &FiberState) -> [(usize, usize); 2] {
    let ctx_lo = (&*state.ctx) as *const libc::ucontext_t as usize;
    let caller_lo = (&*state.caller_ctx) as *const libc::ucontext_t as usize;
    let size = std::mem::size_of::<libc::ucontext_t>();
    [(ctx_lo, ctx_lo + size), (caller_lo, caller_lo + size)]
}

/// Size of every fiber stack. Deep Python recursion inside a fiber is bounded
/// by this; it matches the runtime's remaining recursion headroom assumption.
pub(crate) const FIBER_STACK_SIZE: usize = 1024 * 1024;

/// CPython `code.co_flags` bits used by the derived `gi_code` object. The
/// fiber record has no signature, so only the kind bit and the two flags every
/// generated body carries are known here.
const CO_OPTIMIZED: u32 = 0x0001;
const CO_NEWLOCALS: u32 = 0x0002;
const CO_GENERATOR: u32 = 0x0020;
const CO_COROUTINE: u32 = 0x0080;
const CO_ASYNC_GENERATOR: u32 = 0x0200;

/// Not a valid tagged value. `yield_value` returns it when the suspension
/// point raised (throw/close/cancellation); the pending exception is set.
pub(crate) const YIELD_ERROR: i64 = 2;

/// What a fiber object represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FiberKind {
    /// `def` with `yield`: iterated with `hydro_iter_new`/`hydro_iter_next`.
    Generator,
    /// `async def`: driven by `hydro_await` or `asyncio.run`.
    Coroutine,
    /// `async def` with `yield`: driven by `__anext__`/`asend`.
    AsyncGenerator,
}

/// A suspension request that the driver has to service before the fiber can
/// make progress. Requests are runtime-internal: they are never exposed as
/// Python values.
pub(crate) enum WaitRequest {
    /// `asyncio.sleep(seconds)` inside a fiber.
    Sleep(Duration),
    /// `asyncio.gather(...)` inside a fiber: wait until every listed task is
    /// done (or fails).
    Join(Vec<i64>),
}

/// Which conservative root range of a fiber one registry entry covers.
///
/// The three ranges are not live at the same time:
///
/// * while the fiber is **suspended** (started, unfinished, not running), its
///   private stack and its own saved `ctx` hold live values; `caller_ctx`
///   holds the resumer's registers from the switch *into* the fiber, which the
///   resumer has since restored into its own registers, so those words are
///   stale;
/// * while the fiber is **running**, the resumer is the one suspended: its
///   registers live in `caller_ctx`, the fiber's stack is the thread's current
///   stack (covered by the thread's own stack scan) and `ctx` is stale.
///
/// Scanning a stale range would retain whatever tagged value the previous
/// switch left behind — typically the fiber's own handle, which would make
/// every abandoned generator immortal. The collector therefore asks
/// [`range_is_live`] before scanning an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FiberRootKind {
    /// The private 1 MiB fiber stack.
    Stack,
    /// The fiber's own callee-saved registers (`ctx`).
    Registers,
    /// The resumer's callee-saved registers (`caller_ctx`).
    CallerRegisters,
}

/// Whether the root range `kind` of `fiber` currently holds live values.
///
/// # Safety
///
/// `fiber` must point at a live fiber whose owning thread is parked (or at a
/// fiber owned by the calling thread), so its state flags cannot change while
/// they are read.
pub(crate) unsafe fn range_is_live(fiber: *const FiberState, kind: FiberRootKind) -> bool {
    // SAFETY: caller contract.
    unsafe {
        match kind {
            FiberRootKind::Stack | FiberRootKind::Registers => {
                (*fiber).started && !(*fiber).done && !(*fiber).running
            }
            FiberRootKind::CallerRegisters => (*fiber).running,
        }
    }
}

/// Private fiber stack. Freed as soon as the body finishes (or the object is
/// collected when the body never ran to completion).
struct AlignedStack {
    ptr: *mut u8,
    len: usize,
}

/// Memory a suspended fiber is expected to hold. A stack reserves 1 MiB of
/// address space, but only the pages its frames touched are resident; counting
/// the reservation made 2000 sleeping tasks look like 2 GB of garbage.
const RESIDENT_STACK_BYTES: u64 = 16 * 1024;
/// Number of live fiber stacks, process-wide.
static LIVE_STACKS: AtomicU64 = AtomicU64::new(0);
/// Unraisable reports emitted by finalizers ("Exception ignored in: ...").
static UNRAISABLE_REPORTS: AtomicU64 = AtomicU64::new(0);

/// Bytes the collector charges for all live fiber stacks. Stacks are not heap
/// objects, so the object count alone would let abandoned generators pile up
/// (see `HeapState::collection_due`).
pub(crate) fn live_stack_bytes() -> u64 {
    live_stack_count() * RESIDENT_STACK_BYTES
}

/// Number of fiber stacks currently allocated.
pub(crate) fn live_stack_count() -> u64 {
    LIVE_STACKS.load(Ordering::Relaxed)
}

/// Records one report written through `sys.unraisablehook`.
pub(crate) fn note_unraisable_report() {
    UNRAISABLE_REPORTS.fetch_add(1, Ordering::Relaxed);
}

/// Number of unraisable reports emitted so far.
pub(crate) fn unraisable_reports() -> u64 {
    UNRAISABLE_REPORTS.load(Ordering::Relaxed)
}

/// Most stacks kept for reuse. A finished coroutine hands its stack back here
/// instead of unmapping it: creating and destroying one `mmap` per
/// coroutine (plus its page faults) cost about a quarter of an `asyncio`
/// context switch. The pool only holds standard-sized stacks, so the resident
/// worst case is `FIBER_STACK_POOL_MAX` MiB of already-touched pages (in
/// practice a few KiB per stack: only the top of a stack is touched).
///
/// The bound has to cover the coroutines alive at once in a busy event loop:
/// 100 tasks that each await a nested coroutine hold ~300 stacks, and with a
/// smaller pool every contended `asyncio.Lock` acquisition mapped and unmapped
/// a fresh stack (an `mmap`/`munmap` pair plus page faults, ~15 us).
const FIBER_STACK_POOL_MAX: usize = 1024;

/// Address/length pairs of pooled stacks (the length is always
/// [`FIBER_STACK_SIZE`]). A stack in the pool is not counted as live.
static FIBER_STACK_POOL: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

fn lock_stack_pool() -> std::sync::MutexGuard<'static, Vec<usize>> {
    FIBER_STACK_POOL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Number of finished stacks each thread caches without touching the global
/// pool lock. Two fibers are commonly alive together (a task coroutine and
/// the generator-based coroutine it awaits), so a single slot would still
/// lock once per creation; four covers nested awaits and keeps the hot
/// create/finish path lock-free. Cached stacks are not counted as live, like
/// entries in [`FIBER_STACK_POOL`].
const THREAD_STACK_CACHE_MAX: usize = 4;

struct ThreadStackCache {
    slots: [usize; THREAD_STACK_CACHE_MAX],
}

impl ThreadStackCache {
    const fn new() -> ThreadStackCache {
        ThreadStackCache {
            slots: [0; THREAD_STACK_CACHE_MAX],
        }
    }

    fn take(&mut self) -> usize {
        for slot in &mut self.slots {
            if *slot != 0 {
                return std::mem::take(slot);
            }
        }
        0
    }

    fn put(&mut self, address: usize) -> bool {
        for slot in &mut self.slots {
            if *slot == 0 {
                *slot = address;
                return true;
            }
        }
        false
    }
}

impl Drop for ThreadStackCache {
    fn drop(&mut self) {
        for slot in &mut self.slots {
            let address = std::mem::take(slot);
            if address != 0 {
                return_stack_to_pool_or_unmap(address);
            }
        }
    }
}

thread_local! {
    static FIBER_STACK_CACHE: RefCell<ThreadStackCache> =
        const { RefCell::new(ThreadStackCache::new()) };
}

fn take_cached_stack() -> usize {
    FIBER_STACK_CACHE.with(|cache| cache.borrow_mut().take())
}

fn cache_stack(address: usize) -> bool {
    FIBER_STACK_CACHE.with(|cache| cache.borrow_mut().put(address))
}

/// Pushes a standard-sized stack back onto the process-wide pool, or unmaps
/// it when the pool is full.
fn return_stack_to_pool_or_unmap(address: usize) {
    let mut pool = lock_stack_pool();
    if pool.len() < FIBER_STACK_POOL_MAX {
        pool.push(address);
        return;
    }
    drop(pool);
    // SAFETY: `address` names a standard-sized stack mapped by `AlignedStack::new`.
    unsafe { libc::munmap(address as *mut libc::c_void, FIBER_STACK_SIZE) };
}

/// Upper bound for the frames between the top of a fiber stack and its body
/// (about 750 bytes in a debug build).
const ENTRY_FRAMES_SIZE: usize = 1024;

impl AlignedStack {
    fn new(size: usize) -> Option<AlignedStack> {
        // A pooled stack still holds the words of its previous owner. The
        // collector scans a suspended fiber from its saved stack pointer
        // upwards, and the runtime's own entry frames up there have slots they
        // never write: a stale handle in one kept the previous generator alive,
        // and a group of abandoned generators kept each other alive forever.
        // Generated frames are precise, so clearing the entry frames is enough.
        if size == FIBER_STACK_SIZE {
            let mut address = take_cached_stack();
            if address == 0 {
                address = lock_stack_pool().pop().unwrap_or(0);
            }
            if address != 0 {
                LIVE_STACKS.fetch_add(1, Ordering::Relaxed);
                // SAFETY: the pool only holds unused mappings of
                // `FIBER_STACK_SIZE` bytes, and the range is their upper end.
                unsafe {
                    std::ptr::write_bytes(
                        (address + size - ENTRY_FRAMES_SIZE) as *mut u8,
                        0,
                        ENTRY_FRAMES_SIZE,
                    );
                }
                return Some(AlignedStack {
                    ptr: address as *mut u8,
                    len: size,
                });
            }
        }
        // Anonymous private mapping: every page starts zeroed and is returned
        // to the kernel on release, so a later stack can never inherit stale
        // words that the conservative scan would mistake for live references
        // (a recycled allocator chunk did, and needed a 1 MiB wipe per
        // finished generator). Untouched pages cost nothing.
        // SAFETY: plain anonymous mapping request; the result is checked.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        // Keep each sparse 1 MiB stack on 4 KiB pages. Linux's default
        // transparent-hugepage policy faults in a full 2 MiB huge page on the
        // first stack touch, which makes every freshly mapped coroutine pay a
        // ~60 us zero-fill and 2 MiB of RSS for a few KiB of live frames.
        // Failure is harmless: an older kernel keeps its normal fault policy.
        // SAFETY: `ptr`/`size` name the mapping just created; the advice only
        // changes the backing page granularity.
        unsafe {
            libc::madvise(ptr, size, libc::MADV_NOHUGEPAGE);
        }
        let ptr = ptr.cast::<u8>();
        LIVE_STACKS.fetch_add(1, Ordering::Relaxed);
        Some(AlignedStack { ptr, len: size })
    }

    #[inline(always)]
    fn low(&self) -> usize {
        self.ptr as usize
    }

    #[inline(always)]
    fn high(&self) -> usize {
        self.ptr as usize + self.len
    }

    /// Whether the stack storage has been released already.
    #[inline(always)]
    fn is_released(&self) -> bool {
        self.ptr.is_null() || self.len == 0
    }

    /// Returns the stack storage to the allocator now.
    ///
    /// A finished or closed generator has no use for its private stack, and
    /// waiting for the collector to reclaim the (much smaller) fiber cell
    /// would hold 1 MiB per abandoned generator until the *next* collection.
    /// Idempotent; [`Drop`] releases whatever is left.
    fn release(&mut self) {
        if self.ptr.is_null() || self.len == 0 {
            return;
        }
        let pooled = self.len == FIBER_STACK_SIZE && {
            let address = self.ptr as usize;
            if cache_stack(address) {
                true
            } else {
                let mut pool = lock_stack_pool();
                if pool.len() < FIBER_STACK_POOL_MAX {
                    pool.push(address);
                    true
                } else {
                    false
                }
            }
        };
        if !pooled {
            // SAFETY: the pointer/length pair is exactly what `new` mapped;
            // `release` runs at most once per allocation.
            unsafe { libc::munmap(self.ptr.cast(), self.len) };
        }
        LIVE_STACKS.fetch_sub(1, Ordering::Relaxed);
        self.ptr = std::ptr::null_mut();
        self.len = 0;
    }
}

impl Drop for AlignedStack {
    fn drop(&mut self) {
        self.release();
    }
}

/// Mutable state of one generator or coroutine object.
pub(crate) struct FiberState {
    pub(crate) kind: FiberKind,
    /// Python-visible function name used by `repr`.
    pub(crate) name: String,
    stack: AlignedStack,
    /// Register-switch context. Its address is stable because `FiberState`
    /// lives in a `Box`; the collector scans its callee-saved words.
    ctx: ArchContext,
    /// Continuation of the resumer; scanned for the same reason.
    caller_ctx: ArchContext,
    /// Address of the generated `__hydro_wrap_N` trampoline.
    entry: usize,
    /// Captures followed by the call arguments (the wrapper's `argv`).
    pub(crate) args: Vec<i64>,
    pub(crate) done: bool,
    pub(crate) running: bool,
    /// Set while the fiber executes on its own stack (between the switch into
    /// it and the switch back).
    ///
    /// The concurrent marker uses it to decide whether `saved_roots` may be
    /// read from this object: while active, that set is the thread's live
    /// root set and the running body pushes and pops frames in it, so only
    /// the owning thread's published snapshot may read it. A suspended fiber
    /// (active == false) has a stable set that `trace` can mark directly.
    active: AtomicBool,
    /// Set by the concurrent marker while it walks the suspended body's
    /// activations, which live on the fiber's own stack: a resume waits for it
    /// (see [`FiberState::activate`]).
    scanning: AtomicBool,
    /// Value passed to `hydro_yield` at the last suspension.
    pub(crate) yielded: i64,
    /// Active `yield from` delegate (`gi_yieldfrom`), or `NONE` when the
    /// generator is not currently delegating. The delegate is a heap object
    /// held only by this field while `yield from` drives it, so it is a traced
    /// edge: the outer generator may suspend (`yield`) for an arbitrarily
    /// long time and the delegate must survive collections meanwhile.
    pub(crate) yieldfrom: i64,
    /// Lazily materialised `gi_code` object for this fiber, or `NONE`.
    ///
    /// The fiber record keeps no function value (only the entry address and
    /// the bare name), so the code object is derived from the kind and name on
    /// first access and then cached to keep `gi_code` identity stable.
    pub(crate) code: i64,
    /// Creation-site frames captured while `sys` coroutine origin tracking was
    /// enabled, innermost first. `None` when tracking was off at creation.
    pub(crate) origin: Option<Vec<crate::core::trace::OriginFrame>>,
    /// Lazily materialised `cr_origin` tuple for [`Self::origin`], or `NONE`.
    pub(crate) origin_object: i64,
    /// Return value recorded when the body finished.
    pub(crate) result: i64,
    /// Pending exception captured from the body (`NONE` if none).
    pub(crate) error: i64,
    /// The body has been resumed at least once.
    pub(crate) started: bool,
    /// An async generator that has met [`asyncgen_hooks`] on its first use.
    hooked: bool,
    /// The `finalizer` hook this async generator took over, or `NONE`. The
    /// collector calls it once instead of closing the generator.
    finalizer: i64,
    /// The `finalizer` hook ran; closing the generator is its business now.
    finalizer_called: bool,
    /// The fiber is a generator-based coroutine: `@types.coroutine` marked the
    /// defining function (CPython's `CO_ITERABLE_COROUTINE`). Only such a
    /// generator may be awaited; a plain generator is an iterator, not an
    /// awaitable.
    pub(crate) iterable_coroutine: bool,
    /// Source file and definition line captured when this fiber was created,
    /// so the never-started frame reports the real `f_code` filename and
    /// `co_firstlineno` instead of the runtime pseudo-file.
    unstarted_file: Option<String>,
    unstarted_line: u32,
    /// Frame object reported by `gi_frame`/`cr_frame`/`ag_frame` before the
    /// first resume, or `NONE`.
    ///
    /// CPython allocates the frame when the generator is created, so a
    /// just-created generator already reports a frame (with `f_back == None`)
    /// and `frame.clear()` works on it. Hydro's real activation only exists
    /// once the body runs, so this lazily materialised, argument-less record
    /// stands in until the first resume. It is released by
    /// [`FiberState::release_finished_storage`].
    unstarted_frame: i64,
    /// Value passed to the current (or last) resume; `hydro_yield` returns it
    /// to the generator body.
    pub(crate) sent: i64,
    /// Exception injected by `throw()`/`close()` and raised at the suspended
    /// `yield` when the fiber is resumed.
    pub(crate) injected: Option<i64>,
    /// Exception queued by task cancellation and raised when the fiber next
    /// resumes from a suspension point.
    pub(crate) pending_raise: Option<i64>,
    /// The entry wrapper announced that its `argv` is this fiber's creation
    /// buffer; the target prologue clears the buffer once the arguments are in
    /// frame locals (the wrapper itself cannot clear it before loading).
    pub(crate) args_pending_release: bool,
    /// Tagged handle of this fiber object, recorded by the resume helpers.
    ///
    /// The runtime drives a fiber through raw `FiberState` pointers (`CURRENT`,
    /// `resume_raw`); the tagged value the program used may be held only by a
    /// native local (a coroutine awaited from a native entry point, a generator
    /// driven by `iter_next`), which a precise collection does not scan.
    /// Recording the handle lets the collector keep the executing cell — and
    /// therefore the native stack it runs on — alive for the whole resume.
    pub(crate) self_tag: i64,
    /// Fiber this one is currently awaiting (`NONE` when none). Keeps the
    /// awaited object reachable while the awning fiber is suspended.
    pub(crate) awaiting: i64,
    /// The task has been handed to the asyncio driver at least once.
    pub(crate) scheduled: bool,
    /// The fiber is a task owned by the asyncio loop (`create_task`), so
    /// awaiting it must go through a join instead of resuming it here.
    pub(crate) owned: bool,
    /// `Task.cancel()` was requested; the CancelledError is delivered at the
    /// next resume.
    pub(crate) cancel_requested: bool,
    /// The task finished by propagating `CancelledError`.
    pub(crate) cancelled: bool,
    /// Number of active `await` frames on this fiber's stack, saved across
    /// context switches so nested awaits are bounded per chain.
    pub(crate) await_depth: usize,
    /// `close()` is driving the fiber; a `yield` that resumes afterwards is
    /// an ignored `GeneratorExit`.
    pub(crate) closing: bool,
    /// The current suspension is returning to a fast-path resume, which
    /// guarantees no injected exception, pending cancellation or close
    /// delivery was queued while the generator was suspended. The yield hot
    /// path consumes this marker instead of re-checking those fields.
    fast_resumed: bool,
    /// Cached eligibility for the lean started-generator resume: plain
    /// generator, started, idle, no pending delivery and an empty handler
    /// stack. Refreshed whenever those fields change so the hot path checks
    /// one byte instead of every field.
    fast_plain_ready: bool,
    /// The current suspension is a `yield` propagated out of an `await`ed
    /// generator-based coroutine, not the async generator's own `yield`.
    ///
    /// The async-generator method awaitables distinguish the two: an own
    /// `yield` is reported to them as a `StopIteration(value)`, while a
    /// propagated `await` yield is returned to the awaitable's caller (which
    /// awaits it and sends the result back in).
    pub(crate) await_yield: bool,
    /// An `asend()`/`athrow()` awaitable currently owns this async generator
    /// (CPython's `ag_running_async`). A different awaitable may not start
    /// until the owning one finishes, closes, or raises.
    pub(crate) running_async: bool,
    /// `aclose()` was called on the async generator (CPython's `ag_closed`).
    pub(crate) ag_closed: bool,
    /// The fiber's own handled-exception stack, parked while the resumer
    /// runs (CPython's `gi_exc_state`/`cr_exc_state`).
    pub(crate) handled: Vec<i64>,
    /// Outstanding suspension request, if any.
    pub(crate) request: Option<WaitRequest>,
    /// Stack pointer of the suspended fiber, captured at its last yield.
    ///
    /// Fiber stacks grow down, so `live_sp..stack_high` is the part the
    /// suspended body actually uses; the bytes below it are returned frames
    /// whose stale tagged values must not retain objects (and scanning a whole
    /// 1 MiB stack per suspended generator dominated debug-mode collections).
    live_sp: usize,
    /// GC token of the thread that last drove this fiber (or created it).
    ///
    /// Generator finalization resumes the fiber to run its `finally` blocks,
    /// and a stackful fiber may only be resumed by the thread that owns its
    /// saved root set. The finalizer queue therefore hands a generator only to
    /// this thread (see `run_pending_finalizers`); a fiber whose owner has
    /// exited is abandoned instead of being resumed from a foreign thread.
    drive_token: AtomicU64,
    /// Monotonic completion order, used to report the first failing gather
    /// task.
    pub(crate) finish_seq: u64,
    /// The detached precise root set for the inactive side of the switch.
    ///
    /// While the fiber is suspended this holds the fiber's own frames; while
    /// it runs the fiber's own roots are active and this field is selected by
    /// the thread-local root pointer; the resumer's set is named by
    /// `caller_roots_ptr`. The collector can always scan the inactive side
    /// through [`SavedRoots::frames`]/[`SavedRoots::ranges`].
    pub(crate) saved_roots: SavedRoots,
    /// Raw previous root-set pointer returned by `roots::switch_to` while
    /// this fiber runs; null while suspended.
    caller_roots_ptr: *mut SavedRoots,
    /// Activation records of this fiber's own frames.
    ///
    /// Python frames are thread state, not process state; a suspended fiber's
    /// activations must not appear on the resumer's stack. A record carries
    /// the introspection data it materialised, so a retained frame object of
    /// the suspended fiber keeps working. While the fiber runs, the resumer's
    /// frames stay in their own owner (another fiber or the thread state) and
    /// the active chain is walked lazily below this vector via
    /// [`FiberState::frame_owner`]; no records are copied on resume/suspend.
    pub(crate) saved_frames: exc::FrameStack,
    /// Weak handles to `FrameData` records exposed through `gi_frame` while
    /// this fiber was suspended.
    ///
    /// A frame object returned by `gi_frame` shares the activation record and
    /// therefore points at this fiber's precise slots. When the fiber is
    /// finalised (or its body unwinds without running `hydro_frame_leave`),
    /// those slots die with the stack; [`FiberState::clear_exposed_frames`]
    /// detaches the records first so a retained frame reports empty locals
    /// instead of dangling. Weak handles keep a collected frame object from
    /// pinning the record.
    exposed_frames: Vec<std::sync::Weak<exc::FrameData>>,
    /// Fiber that resumed this one and is currently blocked beneath it
    /// (`null` when suspended or resumed from the thread's own stack).
    ///
    /// CPython keeps one linear frame stack per thread: while a generator
    /// runs, its frame sits on top of the frame that called `next()`/
    /// `send()`/`await`, so `f_back`, `sys._getframe(depth)` and tracebacks
    /// walk across the boundary. The chain is traversed lazily through this
    /// link instead of moving activation records between vectors.
    pub(crate) frame_owner: *mut FiberState,
}

impl FiberState {
    /// Creates a suspended fiber. The body runs on the first resume.
    pub(crate) fn new(
        kind: FiberKind,
        entry: usize,
        name: String,
        args: Vec<i64>,
    ) -> Option<Box<FiberState>> {
        // On x86_64 the private stack and its initial contexts are created on
        // the first resume: a coroutine object that is never awaited (or sits
        // in a large gather batch before the loop runs it) then allocates no
        // 1 MiB stack mapping at all. Other architectures keep their eager
        // ucontext setup, where the boxed context owns internal pointers.
        #[cfg(target_arch = "x86_64")]
        let (stack, ctx, caller_ctx) = (
            AlignedStack {
                ptr: std::ptr::null_mut(),
                len: 0,
            },
            Context {
                rsp: 0,
                rbx: 0,
                rbp: 0,
                r12: 0,
                r13: 0,
                r14: 0,
                r15: 0,
            },
            Context {
                rsp: 0,
                rbx: 0,
                rbp: 0,
                r12: 0,
                r13: 0,
                r14: 0,
                r15: 0,
            },
        );
        #[cfg(not(target_arch = "x86_64"))]
        let stack = AlignedStack::new(FIBER_STACK_SIZE)?;
        #[cfg(not(target_arch = "x86_64"))]
        let (ctx, caller_ctx) = make_arch_contexts(&stack)?;
        #[cfg(target_arch = "x86_64")]
        let (stack_lo, stack_hi) = (0, 0);
        #[cfg(not(target_arch = "x86_64"))]
        let (stack_lo, stack_hi) = (stack.low(), stack.high());
        let state = Box::new(FiberState {
            kind,
            name,
            stack,
            ctx,
            caller_ctx,
            entry,
            args,
            done: false,
            running: false,
            active: AtomicBool::new(false),
            scanning: AtomicBool::new(false),
            yielded: NONE,
            yieldfrom: NONE,
            code: NONE,
            hooked: false,
            finalizer: NONE,
            finalizer_called: false,
            origin: None,
            origin_object: NONE,
            result: NONE,
            error: NONE,
            started: false,
            iterable_coroutine: false,
            unstarted_file: None,
            unstarted_line: 0,
            unstarted_frame: NONE,
            sent: NONE,
            injected: None,
            pending_raise: None,
            args_pending_release: false,
            self_tag: NONE,
            awaiting: NONE,
            scheduled: false,
            owned: false,
            cancel_requested: false,
            cancelled: false,
            await_depth: 0,
            closing: false,
            fast_resumed: false,
            fast_plain_ready: false,
            await_yield: false,
            running_async: false,
            ag_closed: false,
            handled: Vec::new(),
            request: None,
            live_sp: 0,
            drive_token: AtomicU64::new(crate::heap::current_gc_token()),
            finish_seq: 0,
            saved_roots: SavedRoots::default(),
            caller_roots_ptr: std::ptr::null_mut(),
            saved_frames: exc::FrameStack::new(),
            exposed_frames: Vec::new(),
            frame_owner: std::ptr::null_mut(),
        });
        // The three ranges are registered for the object's whole lifetime; the
        // collector consults the fiber's state before scanning one, so a stale
        // register frame left behind by an earlier switch can never retain
        // values. The native caller stack is published per resume instead.
        let [(ctx_lo, ctx_hi), (caller_lo, caller_hi)] = context_root_ranges(&state);
        let fiber = Box::as_ref(&state) as *const FiberState;
        if stack_lo != 0 && stack_hi > stack_lo {
            crate::heap::register_fiber_range(fiber, FiberRootKind::Stack, stack_lo, stack_hi);
        }
        crate::heap::register_fiber_range(fiber, FiberRootKind::Registers, ctx_lo, ctx_hi);
        crate::heap::register_fiber_range(
            fiber,
            FiberRootKind::CallerRegisters,
            caller_lo,
            caller_hi,
        );
        Some(state)
    }

    /// Ensures the private stack and initial switch contexts exist. Called
    /// before the first resume; the x86_64 fiber is stackless until then.
    fn ensure_stack(&mut self) -> bool {
        if !self.stack.is_released() {
            return true;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let Some(stack) = AlignedStack::new(FIBER_STACK_SIZE) else {
                return false;
            };
            let Some((ctx, caller_ctx)) = make_arch_contexts(&stack) else {
                return false;
            };
            let (lo, hi) = (stack.low(), stack.high());
            self.saved_frames.set_stack_low(stack.low());
            self.stack = stack;
            self.ctx = ctx;
            self.caller_ctx = caller_ctx;
            // SAFETY: `self` is a `FiberState` payload allocated in a stable
            // heap cell; registering a root range does not move it.
            let fiber = self as *mut FiberState;
            crate::heap::register_fiber_range(fiber, FiberRootKind::Stack, lo, hi);
            true
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    }

    /// GC token of the thread that last drove (or created) this fiber.
    pub(crate) fn drive_token(&self) -> u64 {
        self.drive_token.load(Ordering::Relaxed)
    }

    /// Recomputes the cached lean-resume eligibility from the fiber state.
    #[inline(always)]
    fn refresh_fast_ready(&mut self) {
        self.fast_plain_ready = self.kind == FiberKind::Generator
            && self.started
            && !self.running
            && !self.closing
            && self.injected.is_none()
            && self.pending_raise.is_none()
            && !self.stack.is_released()
            && self.handled.is_empty();
    }

    /// GC token of the thread that last drove `fiber`.
    ///
    /// # Safety
    ///
    /// `fiber` must point at a live fiber (the token is an atomic read).
    pub(crate) unsafe fn drive_token_of(fiber: *const FiberState) -> u64 {
        // SAFETY: caller contract.
        unsafe { (*fiber).drive_token.load(Ordering::Relaxed) }
    }

    /// Whether the fiber is on the resume chain right now: it executes, or it
    /// resumed another fiber from one of its native frames.
    ///
    /// # Safety
    ///
    /// `fiber` must point at a live fiber whose owning thread is parked (or at
    /// a fiber owned by the calling thread).
    pub(crate) unsafe fn is_running(fiber: *const FiberState) -> bool {
        // SAFETY: caller contract.
        unsafe { (*fiber).running }
    }

    /// Bottom of the live stack of a suspended fiber (0 before the first
    /// yield).
    ///
    /// # Safety
    ///
    /// `fiber` must point at a live fiber whose owning thread is parked (or at
    /// a fiber owned by the calling thread).
    pub(crate) unsafe fn live_stack_pointer(fiber: *const FiberState) -> usize {
        // SAFETY: caller contract.
        unsafe { (*fiber).live_sp }
    }

    /// Abandons a generator whose owner thread has exited.
    ///
    /// The collector cannot run the body from another thread (the fiber's
    /// saved context and root set belong to the dead owner), so the `finally`
    /// blocks are skipped and the object is marked finished to let the sweep
    /// reclaim it.
    pub(crate) fn abandon_without_finalizing(&mut self) {
        self.done = true;
        self.finish_seq = next_finish_seq();
        self.release_finished_storage();
    }

    /// Claims the fiber's activations and roots for the body about to run.
    ///
    /// Marking starts with every thread stopped, so a resume that sees no
    /// marking cannot race with a marker.
    #[inline(always)]
    fn activate(&self) {
        if crate::heap::marking() {
            self.active.store(true, Ordering::SeqCst);
            while self.scanning.load(Ordering::SeqCst) {
                std::hint::spin_loop();
            }
        } else {
            self.active.store(true, Ordering::Release);
        }
    }

    /// Detaches every `gi_frame` record exposed for this suspended fiber.
    ///
    /// The fibers' precise slots die with its stack, so the records must stop
    /// reporting them as live locals. A frame object that outlives the fiber
    /// then reports empty locals (the same shape CPython leaves after a frame
    /// is cleared), never a dangling slot array.
    fn clear_exposed_frames(&mut self) {
        if self.exposed_frames.is_empty() {
            return;
        }
        for weak in self.exposed_frames.drain(..) {
            if let Some(data) = weak.upgrade() {
                data.locals.base.store(0, Ordering::Relaxed);
                data.locals.slots.store(0, Ordering::Relaxed);
            }
        }
    }

    /// Tracks a `FrameData` materialised for `gi_frame` so
    /// [`Self::clear_exposed_frames`] can detach it when the fiber dies.
    fn remember_exposed_frame(&mut self, data: &std::sync::Arc<exc::FrameData>) {
        // Dead handles cannot be upgraded later; drop them before comparing
        // addresses so a reused allocation is registered again.
        self.exposed_frames.retain(|weak| weak.strong_count() > 0);
        if self
            .exposed_frames
            .iter()
            .any(|weak| weak.as_ptr() == std::sync::Arc::as_ptr(data))
        {
            return;
        }
        self.exposed_frames.push(std::sync::Arc::downgrade(data));
    }

    /// Materialises (once) the stand-in frame a never-started fiber reports
    /// through `gi_frame`/`cr_frame`/`ag_frame`.
    fn unstarted_frame_object(&mut self) -> i64 {
        if self.unstarted_frame != NONE {
            return self.unstarted_frame;
        }
        let kind_flag = match self.kind {
            FiberKind::Generator => CO_GENERATOR,
            FiberKind::Coroutine => CO_COROUTINE,
            FiberKind::AsyncGenerator => CO_ASYNC_GENERATOR,
        };
        let first_line = self.unstarted_line;
        let data = std::sync::Arc::new(exc::FrameData {
            name: self.name.clone(),
            module: std::sync::Mutex::new(String::new()),
            file: self
                .unstarted_file
                .clone()
                .unwrap_or_else(|| "<hydro>".to_string()),
            first_line: std::sync::atomic::AtomicU32::new(first_line),
            line: std::sync::atomic::AtomicU32::new(first_line),
            live_line: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            flags: std::sync::atomic::AtomicU32::new(CO_OPTIMIZED | CO_NEWLOCALS | kind_flag),
            argcount: std::sync::atomic::AtomicUsize::new(0),
            trace: std::sync::Mutex::new(NONE),
            trace_lines: std::sync::atomic::AtomicBool::new(true),
            trace_opcodes: std::sync::atomic::AtomicBool::new(false),
            parent: None,
            locals: exc::FrameLocals {
                base: std::sync::atomic::AtomicUsize::new(0),
                slots: std::sync::atomic::AtomicUsize::new(0),
                names: Vec::new(),
                snapshot: std::sync::Mutex::new(None),
            },
            object: std::sync::Mutex::new((0, NONE)),
            object_root: std::sync::Mutex::new(None),
            live: std::sync::atomic::AtomicBool::new(false),
        });
        self.unstarted_frame = value::frame_new(data);
        self.unstarted_frame
    }

    /// Drops the storage and references a finished fiber no longer needs.
    ///
    /// CPython clears a generator frame when the body finishes or is closed:
    /// its locals, parameters and stale stack slots must stop retaining
    /// objects (`test_close_releases_frame_locals`, `test_close_clears_frame`).
    /// The fiber's private stack stays a lifetime GC root range, so the bytes
    /// that held locals are zeroed instead of only being logically dead; the
    /// saved register contexts are cleared for the same reason. Called on the
    /// resumer's stack after a resume that finished the body (never while the
    /// fiber runs), and after a never-started generator is closed.
    fn release_finished_storage(&mut self) {
        // Free the creation buffer outright: the fiber is finished, so no
        // later resume will reuse its capacity.
        if self.args.capacity() != 0 {
            self.args = Vec::new();
        }
        self.yielded = NONE;
        self.sent = NONE;
        self.yieldfrom = NONE;
        self.awaiting = NONE;
        self.injected = None;
        self.pending_raise = None;
        self.fast_resumed = false;
        self.fast_plain_ready = false;
        self.request = None;
        self.unstarted_frame = NONE;
        self.unstarted_file = None;
        self.unstarted_line = 0;
        self.clear_exposed_frames();
        self.saved_frames.clear();
        // The fiber's own precise roots point at the stack that is about to
        // be wiped; drop the descriptors so no collection walks them.
        self.saved_roots.clear();
        self.frame_owner = std::ptr::null_mut();
        // The stack storage is released at the end of this function, so it is
        // not wiped word by word first (1 MiB of stores per finished generator
        // dominated generator-heavy programs). The collector skips the range
        // once `done` is set and the frame records above were cleared.
        // SAFETY: both contexts are owned storage of `self`; a finished fiber
        // is never switched to again.
        unsafe {
            clear_arch_context(&mut self.ctx);
            clear_arch_context(&mut self.caller_ctx);
        }
        // The stack storage is dead with the body: release the 1 MiB now
        // instead of waiting for the collector to reclaim the (much smaller)
        // fiber cell in a later cycle. The registered range is skipped by the
        // collector because `done` is set, and `Drop` unregisters it.
        self.stack.release();
    }

    /// Marks the values owned by this object. The fiber stack and the two
    /// register contexts are scanned separately by the collector.
    ///
    /// The detached root set is marked only while the fiber is suspended: a
    /// running fiber's set is the thread's live root set, which the owning
    /// thread publishes at its safepoints (and which the body mutates, so
    /// reading it from the concurrent marker would race). The resumer's root
    /// set needs no marking here either: `running_fiber_roots` appends every
    /// resumer set of a running chain to the owner's published roots.
    pub(crate) fn trace(&self, mark: fn(i64)) {
        for &arg in &self.args {
            mark(arg);
        }
        mark(self.yielded);
        mark(self.yieldfrom);
        mark(self.unstarted_frame);
        mark(self.code);
        mark(self.origin_object);
        mark(self.finalizer);
        mark(self.result);
        mark(self.error);
        mark(self.sent);
        mark(self.awaiting);
        for &handled in &self.handled {
            mark(handled);
        }
        if let Some(injected) = self.injected {
            mark(injected);
        }
        if let Some(pending) = self.pending_raise {
            mark(pending);
        }
        if let Some(WaitRequest::Join(tasks)) = &self.request {
            for &task in tasks {
                mark(task);
            }
        }
        self.scanning.store(true, Ordering::SeqCst);
        if !self.active.load(Ordering::SeqCst) {
            let mut generated = Vec::new();
            self.saved_frames.append_roots(&mut generated);
            roots::mark_precise(&generated, &[], mark);
            roots::mark_precise(self.saved_roots.frames(), self.saved_roots.ranges(), mark);
        }
        self.scanning.store(false, Ordering::Release);
    }
}

impl Drop for FiberState {
    fn drop(&mut self) {
        // Drop the precise root descriptors before anything they point at is
        // freed. `clear` only drops the vectors: it never dereferences a slot,
        // so a stale frame on a dead fiber stack cannot be scanned here.
        self.saved_roots.clear();
        // Detach frame records that still point at this fiber's slots before
        // the activation records (and the stack) go away.
        self.clear_exposed_frames();
        // A fiber being collected has no live frames; releasing them here
        // keeps a retained record from pinning a dead stack's metadata.
        self.saved_frames.clear();
        self.frame_owner = std::ptr::null_mut();
        // The lifetime root ranges must be gone before the stack and the
        // contexts are freed. Entries are matched by the fiber payload, so a
        // recycled stack or context address can never unregister a live
        // fiber's range.
        crate::heap::unregister_fiber_ranges(self as *mut FiberState);
    }
}

thread_local! {
    /// The fiber that is currently running on this thread, or null for the
    /// native context. A plain pointer avoids carrying an unused resume value
    /// through every context switch.
    static CURRENT: Cell<*mut FiberState> = const { Cell::new(std::ptr::null_mut()) };
    /// Chain depth of active `await` frames on the running fiber. Saved into
    /// [`FiberState::await_depth`] across a context switch, so unrelated
    /// tasks never accumulate each other's depth.
    static AWAIT_DEPTH: Cell<usize> = const { Cell::new(0) };
    /// A native helper suspended the running fiber and just resumed it
    /// (`asyncio.sleep`, a task join). Under the eager await model such a
    /// helper has already completed its `await` by the time it returns, so an
    /// immediately following `await` of its `None` result is that completion,
    /// not an attempt to await a missing awaitable.
    static EAGER_RESUME: Cell<bool> = const { Cell::new(false) };
}

/// Upper bound for nested `await` chains. Each level keeps a Rust frame plus
/// the awaited fiber's trampoline alive; a chain this deep is already far
/// beyond useful programs and a `RuntimeError` is better than a stack probe.
const MAX_AWAIT_DEPTH: usize = 512;

/// Decrements [`AWAIT_DEPTH`] when an `await` frame exits (including when
/// the exception path unwinds through it).
struct AwaitDepthGuard;

impl AwaitDepthGuard {
    fn enter() -> Option<AwaitDepthGuard> {
        let depth = AWAIT_DEPTH.with(|cell| {
            let depth = cell.get() + 1;
            cell.set(depth);
            depth
        });
        if depth > MAX_AWAIT_DEPTH {
            AWAIT_DEPTH.with(|cell| cell.set(depth - 1));
            None
        } else {
            Some(AwaitDepthGuard)
        }
    }
}

impl Drop for AwaitDepthGuard {
    fn drop(&mut self) {
        AWAIT_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
    }
}

// -------------------------------------------------------------------------
// Recursion and native stack accounting
// -------------------------------------------------------------------------

/// Native stack kept free below the running frame. The exception path and
/// the collector both need headroom, and exceeding the guard page aborts the
/// process, so a call that would leave less than this raises `RecursionError`
/// instead.
pub(crate) const STACK_RESERVE: usize = 128 * 1024;

/// Charges one Python call frame against `sys.getrecursionlimit()`.
///
/// The counter is thread state (CPython's `py_recursion_remaining`), shared
/// by every fiber on the thread: a generator resumed from a Python call runs
/// on the same native stack chain, so its frames must count on top of the
/// resumer's. The counter is never swapped with a fiber — only the
/// *physical* stack (and the `await` chain tracked in `AWAIT_DEPTH`) is.
///
/// The guard combines the configured depth with a hard byte budget so a
/// single pathological Rust frame cannot reach the guard page between two
/// checks: a raised limit never turns into a stack overflow abort.
struct CallDepthGuard;

/// Cached native stack bounds of the context currently running on this
/// thread, kept beside the call-depth counter so the dynamic call fast path
/// needs one TLS access instead of looking up both `CURRENT` and the native
/// bounds separately.
///
/// Stored as a plain `(low, high)` pair so the hot checks avoid matching an
/// enum tag: `(0, 0)` means unloaded, `usize::MAX` marks unavailable bounds,
/// and any other `low` is a real stack range (native stack mappings never
/// start at address zero).
#[derive(Clone, Copy)]
struct StackBoundsState {
    low: usize,
    high: usize,
}

impl StackBoundsState {
    const UNLOADED: Self = Self { low: 0, high: 0 };
    const UNAVAILABLE: Self = Self {
        low: usize::MAX,
        high: 0,
    };

    #[inline]
    const fn bounds(low: usize, high: usize) -> Self {
        Self { low, high }
    }

    #[inline]
    fn loaded(self) -> Option<(usize, usize)> {
        if self.low == 0 || self.low == usize::MAX {
            None
        } else {
            Some((self.low, self.high))
        }
    }
}

thread_local! {
    /// Call-depth counter and cached bounds/token for this thread. Separate
    /// plain `Cell`s keep every access a direct local-exec TLS offset (the
    /// grouped `UnsafeCell` forced an initial-exec GOT lookup on each read).
    static CALL_DEPTH: Cell<usize> = const { Cell::new(0) };
    static CALL_BOUNDS: Cell<StackBoundsState> =
        const { Cell::new(StackBoundsState::UNLOADED) };
    static CALL_GC_TOKEN: Cell<u64> = const { Cell::new(0) };
}

#[inline(always)]
fn call_state_gc_token() -> u64 {
    // Every thread that starts a fiber seeds this cache in the slow first
    // resume, so a fast resume only reads it.
    CALL_GC_TOKEN.with(Cell::get)
}

#[inline]
fn cached_stack_bounds() -> Option<(usize, usize)> {
    // A running fiber's own stack range wins: the fast generator resume path
    // no longer rewrites the call-state bounds on every resume, so derive
    // them from CURRENT while a fiber is active and fall back to the cached
    // native range on the main context.
    if let Some(bounds) = current_stack_bounds() {
        return Some(bounds);
    }
    let bounds = CALL_BOUNDS.with(Cell::get);
    if bounds.low != 0 {
        return bounds.loaded();
    }
    match crate::heap::native_stack_bounds_cached() {
        Some((low, high)) => {
            CALL_BOUNDS.with(|cell| cell.set(StackBoundsState::bounds(low, high)));
            Some((low, high))
        }
        None => {
            CALL_BOUNDS.with(|cell| cell.set(StackBoundsState::UNAVAILABLE));
            None
        }
    }
}

#[inline]
fn headroom_with(sp: usize) -> Option<usize> {
    let (low, high) = cached_stack_bounds()?;
    // `sp` outside the range means the bounds describe another stack (or a
    // custom thread); nothing reliable can be concluded, so stay permissive.
    if sp <= low || sp > high {
        return None;
    }
    Some(sp - low)
}

impl CallDepthGuard {
    /// Enters one Python call. `None` means the limit was reached; the caller
    /// raises `RecursionError` (no exception is raised here, so the caller
    /// stays in control of the message and the frame).
    #[inline]
    fn enter() -> Option<CallDepthGuard> {
        let next = CALL_DEPTH.with(Cell::get) + 1;
        if next > crate::modules::recursion_limit() {
            return None;
        }
        let sp = stack_pointer();
        if headroom_with(sp).is_some_and(|left| left < STACK_RESERVE) {
            return None;
        }
        CALL_DEPTH.with(|cell| cell.set(next));
        Some(CallDepthGuard)
    }
}

impl Drop for CallDepthGuard {
    #[inline]
    fn drop(&mut self) {
        CALL_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
    }
}

/// Depth of the Python call chain currently running on this thread.
///
/// CPython reports `py_recursion_limit - py_recursion_remaining`, i.e. the number
/// of Python frames that are live; `sys.setrecursionlimit` (modules/mod.rs)
/// rejects a limit at or below that value and puts it in the error message.
/// The frame chain is the authoritative count here: generated code enters one
/// activation per function, including statically resolved calls that never pass
/// through [`enter_python_call`]. The depth guard's counter is folded in with
/// `max` so a dynamic call observed without a matching frame (a native re-entry)
/// is still accounted for.
pub(crate) fn recursion_depth() -> usize {
    let calls = CALL_DEPTH.with(Cell::get);
    calls.max(exc::frame_depth())
}

/// Checks that one more Python call fits in the configured recursion limit and
/// in the native stack, returning the guard that unwinds the charge.
///
/// The caller raises `RecursionError` with CPython's
/// `"maximum recursion depth exceeded"` message when this returns `None`. The
/// JIT call helper (`core::methods::call`) and the interpreter's call arm are
/// the entry points that must use it; a fiber resume uses it too, because the
/// resumed body executes on the resumer's native stack chain.
#[inline]
pub(crate) fn enter_python_call() -> Option<impl Drop> {
    CallDepthGuard::enter()
}

/// Address of a live stack slot, used as the current stack pointer.
///
/// The stack grows down on every supported target, so the space left in a
/// context is `sp - low`.
#[inline]
fn stack_pointer() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let sp: usize;
        // SAFETY: reading the stack pointer has no memory effect and cannot
        // trap; `preserves_flags`/`nomem`/`nostack` describe that exactly.
        unsafe {
            std::arch::asm!(
                "mov {}, rsp",
                out(reg) sp,
                options(nomem, nostack, preserves_flags)
            );
        }
        sp
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let marker = 0u8;
        std::hint::black_box(&marker) as *const u8 as usize
    }
}

/// Bytes of native stack still available in the running context: the fiber's
/// private stack inside a fiber, the thread's stack otherwise.
#[inline]
pub(crate) fn stack_headroom() -> Option<usize> {
    let sp = stack_pointer();
    headroom_with(sp)
}

/// Lowest stack pointer that leaves [`STACK_RESERVE`] free in the running
/// context, or 0 when its bounds are unknown.
pub(crate) fn stack_limit() -> usize {
    cached_stack_bounds().map_or(0, |(low, _)| low + STACK_RESERVE)
}

/// Whether at least `need` bytes of native stack remain in this context.
/// Unknown bounds count as room: the depth counter still bounds the chain.
#[inline]
pub(crate) fn stack_has_room(need: usize) -> bool {
    stack_headroom().map(|left| left >= need).unwrap_or(true)
}

/// Whether native code that recurses over nested values may go one level deeper.
/// CPython 3.14 bounds such recursion by the C stack, not by
/// `sys.getrecursionlimit()`; the caller raises `RecursionError` on `false`.
#[inline]
pub(crate) fn may_nest() -> bool {
    stack_has_room(2 * STACK_RESERVE)
}

/// Switches the cached stack bounds to `ptr`'s private fiber stack and returns
/// the previous state for [`restore_stack_bounds`].
///
/// # Safety
///
/// `ptr` must point at a live fiber owned by the calling thread.
#[inline]
fn enter_fiber_bounds(ptr: *mut FiberState) -> StackBoundsState {
    // SAFETY: caller contract; the stack bounds are fixed for the fiber's
    // lifetime.
    let (low, high) = unsafe { ((*ptr).stack.low(), (*ptr).stack.high()) };
    CALL_BOUNDS.with(|cell| cell.replace(StackBoundsState::bounds(low, high)))
}

#[inline]
fn restore_stack_bounds(previous: StackBoundsState) {
    CALL_BOUNDS.with(|cell| cell.set(previous));
}

/// The exception every call entry point raises when
/// [`enter_python_call`] refuses a call (CPython's wording for both the depth
/// and the stack-headroom limit).
pub(crate) fn recursion_error() -> i64 {
    exc::raise_with_message(RECURSION_ERROR, "maximum recursion depth exceeded")
}

/// Refuses a resume that would overflow the running stack and reports it as a
/// finished fiber whose body raised `RecursionError`.
///
/// # Safety
///
/// `ptr` must point at a live fiber.
#[cold]
#[inline(never)]
unsafe fn refuse_resume(ptr: *mut FiberState) -> bool {
    // SAFETY: caller contract.
    unsafe {
        recursion_error();
        let error = exc::pending_value();
        let _ = exc::clear();
        (*ptr).error = error;
        // The body was entered (and is now closed): a closed generator no
        // longer accepts `send` values, matching CPython's gen_send_ex.
        (*ptr).started = true;
        (*ptr).done = true;
        (*ptr).finish_seq = next_finish_seq();
        (*ptr).release_finished_storage();
        true
    }
}

/// Completion counter shared by every thread.
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_finish_seq() -> u64 {
    NEXT_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// PEP 479 message for a `StopIteration`/`StopAsyncIteration` that escaped a
/// fiber body, or `None` when the exception propagates unchanged.
///
/// CPython distinguishes the three fiber kinds because the message ends up in
/// the `RuntimeError` users see (`stopiteration_error`).
fn pep479_message(kind: FiberKind, tag: u32) -> Option<&'static str> {
    match (kind, tag) {
        (FiberKind::Generator, STOP_ITERATION) => Some("generator raised StopIteration"),
        (FiberKind::Coroutine, STOP_ITERATION) => Some("coroutine raised StopIteration"),
        (FiberKind::AsyncGenerator, STOP_ITERATION) => Some("async generator raised StopIteration"),
        (FiberKind::AsyncGenerator, STOP_ASYNC_ITERATION) => {
            Some("async generator raised StopAsyncIteration")
        }
        _ => None,
    }
}

/// Entry point of every fiber stack. Reads the active fiber from the
/// thread-local installed by [`resume_raw`] (never through varargs), calls the
/// generated trampoline, records the result or pending exception, and swaps
/// back for good.
extern "C" fn fiber_trampoline() {
    let ptr = CURRENT.with(Cell::get);
    if ptr.is_null() {
        // Nothing to run: never return into uninitialised stack memory.
        std::process::abort();
    }
    // SAFETY: `resume_raw` keeps this fiber alive and installed it here.
    let (entry, args) = unsafe { ((*ptr).entry, &(*ptr).args as *const Vec<i64>) };
    // SAFETY: the generated wrapper has exactly this signature. The argument
    // buffer lives in the fiber object, which outlives the call.
    let body: extern "C" fn(*const i64) -> i64 = unsafe { std::mem::transmute(entry) };
    let result = body(unsafe { (*args).as_ptr() });
    // SAFETY: as above; no other reference to the fiber is live on this stack.
    unsafe {
        (*ptr).result = result;
        if exc::pending() {
            let mut error = exc::pending_value();
            let kind = (*ptr).kind;
            // PEP 479 (CPython's `stopiteration_error`): a StopIteration
            // escaping a generator body never reaches the caller.
            if let Some(message) =
                value::exception_data(error).and_then(|data| pep479_message(kind, data.tag))
            {
                exc::raise_generator_stop(error, message);
                error = exc::pending_value();
            }
            (*ptr).error = error;
            if value::exception_data(error).map(|data| data.tag) == Some(exc::CANCELLED_ERROR) {
                (*ptr).cancelled = true;
            }
            let _ = exc::clear();
        }
        (*ptr).finish_seq = next_finish_seq();
        (*ptr).done = true;
    }
    // SAFETY: the fiber is done; swap back to the resumer and never return.
    unsafe { finish_switch(ptr) };
}

/// Detaches the resumer link when this fiber suspends or finishes.
///
/// The resumer's activations stay in their own vector (or in the thread
/// state); only the ownership link is cleared, so a suspended fiber exposes
/// only its own frames without copying any activation record.
///
/// # Safety
///
/// `ptr` must point at the currently running fiber.
unsafe fn detach_caller_frames(ptr: *mut FiberState) {
    // SAFETY: caller contract.
    unsafe {
        (*ptr).frame_owner = std::ptr::null_mut();
    }
}

/// Restores the caller's stack bounds, records the fiber as finished and
/// swaps back. Never returns.
///
/// # Safety
///
/// `ptr` must point at the currently running fiber.
unsafe fn finish_switch(ptr: *mut FiberState) {
    // SAFETY: caller contract; this fiber owns its stack and is running on it.
    unsafe {
        (*ptr).running = false;
        // The body returned: its precise roots die with this frame. Drop the
        // active set (without scanning it) and make the resumer's roots
        // current again before its native context becomes reachable.
        if (*ptr).kind != FiberKind::Generator {
            (*ptr).await_depth = AWAIT_DEPTH.with(Cell::get);
        }
        roots::switch_back((*ptr).caller_roots_ptr);
        (*ptr).active.store(false, Ordering::Release);
        (*ptr).caller_roots_ptr = std::ptr::null_mut();
        // The fiber's activations are dead with its stack; restore the
        // resumer's frame stack before its native context runs again.
        detach_caller_frames(ptr);
        // A body that unwound without running every `hydro_frame_leave` must
        // not keep dead activation records (and the `FrameData` they cached)
        // alive: a finished fiber has no live frames. Exposed `gi_frame`
        // records point at this stack, so detach them before clearing.
        (*ptr).yieldfrom = NONE;
        (*ptr).clear_exposed_frames();
        (*ptr).saved_frames.abandon();
        // The context must never be resumed once the body returned. Save the
        // fiber's (dead) continuation into its own slot and switch to the
        // resumer (`caller_ctx`).
        switch_from_fiber(ptr);
    }
    std::process::abort();
}

/// Restores the caller's stack bounds and switches back to the resumer.
///
/// The fiber stack and both contexts are registered as GC roots for the whole
/// fiber lifetime ([`FiberState::new`]), and the context switch itself saves
/// the callee-saved register words into `ctx`, so no registry or snapshot
/// work happens here.
///
/// # Safety
///
/// `ptr` must point at the currently running fiber.
unsafe fn suspend_switch(ptr: *mut FiberState) {
    // SAFETY: caller contract; this fiber owns its stack and is running on it.
    unsafe {
        (*ptr).running = false;
        // Only the bytes above this point belong to the suspended body.
        (*ptr).live_sp = stack_pointer();
        // Park this fiber's precise roots in the fiber object, where the
        // collector can still find them, and restore the resumer's set.
        if (*ptr).kind != FiberKind::Generator {
            (*ptr).await_depth = AWAIT_DEPTH.with(Cell::get);
        }
        roots::switch_back((*ptr).caller_roots_ptr);
        // The fiber's own root set is inert again: the concurrent marker may
        // read it now (it is no longer mutated until the next resume).
        (*ptr).active.store(false, Ordering::Release);
        (*ptr).caller_roots_ptr = std::ptr::null_mut();
        // The resumer's activations go back to their owner; a suspended fiber
        // never exposes its caller's frames.
        detach_caller_frames(ptr);
        // Save the fiber's continuation into `ctx` and switch back to the
        // resumer (`caller_ctx`).
        switch_from_fiber(ptr);
    }
    // Resumed: the switch restored the fiber's callee-saved registers.
}

/// Lean suspend for a plain generator (`yield_value_impl`'s hot path).
///
/// Identical to [`suspend_switch`] for `FiberKind::Generator`, which does not
/// touch the await-chain depth.
#[inline(always)]
unsafe fn suspend_switch_generator(ptr: *mut FiberState) {
    // SAFETY: caller contract; this fiber owns its stack and is running on it.
    unsafe {
        (*ptr).running = false;
        (*ptr).live_sp = stack_pointer();
        roots::switch_back_non_null((*ptr).caller_roots_ptr);
        (*ptr).active.store(false, Ordering::Release);
        (*ptr).caller_roots_ptr = std::ptr::null_mut();
        (*ptr).frame_owner = std::ptr::null_mut();
        switch_from_fiber(ptr);
    }
}

/// Raises CPython's "already executing" error when `ptr` is currently on the
/// native stack and returns whether it did.
///
/// A fiber can be re-entered from its own body or from a generator/coroutine
/// it resumed: both are still executing. CPython's `gen_send_ex2` rejects the
/// resume with `ValueError` (async generators keep the runtime's existing
/// `RuntimeError` wording) and leaves the executing fiber completely
/// untouched, so its `gi_running` state and pending suspension stay valid.
fn reject_when_running(ptr: *mut FiberState) -> bool {
    // SAFETY: `ptr` is a live fiber owned by the calling thread.
    unsafe {
        if !(*ptr).running {
            return false;
        }
        match (*ptr).kind {
            FiberKind::Generator => {
                exc::raise_with_message(VALUE_ERROR, "generator already executing");
            }
            FiberKind::Coroutine => {
                exc::raise_with_message(VALUE_ERROR, "coroutine already executing");
            }
            FiberKind::AsyncGenerator => {
                exc::raise_with_message(RUNTIME_ERROR, "async generator already executing");
            }
        }
    }
    true
}

/// Whether a trace/profile callback is active on this thread.
///
/// The exported global counter is the sum of installed hooks on every thread;
/// when it is zero no hook can be installed here, so the per-thread state
/// check is skipped on the common no-hook path.
#[inline(always)]
fn hooks_active_fast() -> bool {
    crate::abi::trace_line_active() && crate::core::trace::hooks_active()
}

/// Whether `ptr` can take the lean plain-generator resume path.
///
/// The fast path keeps the generator's existing stack, has no exceptional
/// control transfer pending, no trace/profile callback and no exception
/// handler state to swap; every other fiber/state falls back to
/// [`resume_raw_slow`], which owns first starts, coroutines, async generators,
/// `throw()`/`close()` delivery and tracing.
#[inline(always)]
pub(crate) unsafe fn fast_generator_resume_eligible(ptr: *mut FiberState) -> bool {
    // SAFETY: caller contract; `ptr` is a live fiber.
    unsafe { (*ptr).fast_plain_ready && !hooks_active_fast() && exc::handlers_state_empty() }
}

/// Lean resume for a started, idle plain generator.
///
/// Semantically identical to the slow path's generator branch: charges the
/// recursion depth and stack reserve, switches the precise root set, frame
/// stack, current-fiber/stack bounds and auxiliary caller range, runs the
/// switch, then restores them and parks any handler stack the body left
/// active when it suspended.
/// Try the lean plain-generator resume, returning the completion flag.
///
/// Checks eligibility once and loads the fiber stack bounds once for the
/// resume body instead of repeating the field/stack probes in two helpers.
#[inline(always)]
pub(crate) unsafe fn try_resume_generator_fast(ptr: *mut FiberState, value: i64) -> Option<bool> {
    // SAFETY: caller verified `ptr` is a live fiber payload.
    unsafe {
        if !fast_generator_resume_eligible(ptr) {
            return None;
        }
        Some(resume_generator_fast_bounds(ptr, value))
    }
}

#[inline(always)]
unsafe fn resume_generator_fast_bounds(ptr: *mut FiberState, value: i64) -> bool {
    // SAFETY: caller verified the fast-path preconditions.
    unsafe {
        // Started generators were entered through the slow first start, which
        // loaded the resumer's native stack bounds; this state is never
        // unloaded. Fast resumes keep that native cache untouched: while the
        // fiber runs, stack-bound queries derive the private range from
        // `CURRENT`, so no TLS bounds save/store/restore is needed per resume.
        let previous_bounds = CALL_BOUNDS.with(Cell::get);
        debug_assert!(previous_bounds.low != 0);
        // Record this thread as the fiber's driver while the same TLS slot is
        // already open; skip the atomic store when unchanged.
        let token = call_state_gc_token();
        (*ptr).drive_token.store(token, Ordering::Relaxed);
        (*ptr).sent = value;
        (*ptr).running = true;
        (*ptr).fast_plain_ready = false;
        (*ptr).fast_resumed = true;
        // Park the resumer's precise roots in the fiber object and install
        // this fiber's set; a started generator always has an initialized
        // resumer root set, so the non-null swap skips the first-start branch.
        let caller_roots = roots::switch_to_non_null(&mut (*ptr).saved_roots);
        debug_assert!(!caller_roots.is_null());
        (*ptr).caller_roots_ptr = caller_roots;
        // Install this fiber as current and read the previous one in one TLS
        // access; no allocation or safepoint runs before the switch below.
        let outer = CURRENT.with(|cell| cell.replace(ptr));
        // Fast eligibility cleared `fast_plain_ready` while the fiber runs,
        // so a re-entrant resume cannot reach this path and CURRENT can never
        // already name this suspended generator; the previous current fiber
        // (if any) is the frame owner and nesting flag directly.
        debug_assert!(outer != ptr);
        let nested = !outer.is_null();
        (*ptr).frame_owner = outer;
        if !nested {
            // Publish the live part of the resumer's native frames. On an
            // outermost resume the previous call-state bounds are this
            // thread's native stack range; `sp` is the start of the live
            // resumer frames.
            let sp = stack_pointer();
            crate::heap::set_aux_main(sp, previous_bounds.high);
        }
        let previous_frames = exc::switch_frame_stack(&mut (*ptr).saved_frames);
        // From here the body mutates `saved_roots`; the concurrent marker must
        // use the owner thread's published snapshot instead of reading it.
        (*ptr).activate();
        switch_to_fiber(ptr);
        CURRENT.with(|cell| cell.set(outer));
        exc::restore_frame_stack(previous_frames);
        if !nested {
            // Back on the resumer's stack: drop the auxiliary caller range
            // after restoring the TLS state so the shared-mode branch has no
            // live restore values to preserve.
            crate::heap::clear_aux_main();
        }
        // A body that yielded inside an `except`/`finally` left its handler
        // stack active; park it on the fiber so the caller's state is clean.
        if !exc::handlers_state_empty() {
            (*ptr).handled = exc::leave_fiber_handlers(true);
        }
        if (*ptr).done {
            (*ptr).release_finished_storage();
            true
        } else {
            // The fast resume preconditions guarantee Generator kind, started,
            // idle, no pending delivery and a non-released stack. Only the
            // handler stack and closing flag can differ after the body ran.
            (*ptr).fast_plain_ready = !(*ptr).closing && (*ptr).handled.is_empty();
            false
        }
    }
}

/// Resumes `ptr` and reports whether it finished.
///
/// # Safety
///
/// `ptr` must point at a live fiber object.
#[inline]
pub(crate) unsafe fn resume_raw(ptr: *mut FiberState, value: i64) -> bool {
    // SAFETY: caller contract.
    unsafe {
        if (*ptr).done {
            return true;
        }
        if let Some(done) = try_resume_generator_fast(ptr, value) {
            return done;
        }
        resume_raw_slow(ptr, value)
    }
}

/// Full resume path: first starts, coroutines/async generators, injected
/// exceptions, active handler stacks and trace hooks.
///
/// # Safety
///
/// `ptr` must point at a live fiber object.
pub(crate) unsafe fn resume_raw_slow(ptr: *mut FiberState, value: i64) -> bool {
    // SAFETY: caller contract.
    unsafe {
        if (*ptr).done {
            return true;
        }
        if reject_when_running(ptr) {
            // The exception is pending; the fiber keeps running.
            return false;
        }
        if !(*ptr).ensure_stack() {
            exc::raise_with_message(MEMORY_ERROR, "cannot allocate a generator/coroutine stack");
            let error = exc::pending_value();
            let _ = exc::clear();
            (*ptr).error = error;
            (*ptr).started = true;
            (*ptr).done = true;
            (*ptr).finish_seq = next_finish_seq();
            (*ptr).release_finished_storage();
            return true;
        }
        // A resume is a Python call: the body runs on this thread's native
        // stack chain (on a fiber stack when the resumer is itself a fiber).
        // Refuse instead of switching when the recursion limit or the stack
        // reserve is reached; the guard page would abort the process.
        let Some(_call) = enter_python_call() else {
            return refuse_resume(ptr);
        };
        // A resumed generator/coroutine is a Python `call`: CPython raises a
        // trace/profile `call` event on every resume, not just the first (the
        // first is reported by the frame's own entry). The fiber's suspended
        // activations are its own records at this point; the resumer link is
        // installed below only afterwards.
        if (*ptr).started && hooks_active_fast() {
            let data = exc::top_frame_in(&(*ptr).saved_frames);
            crate::core::trace::call_event_for(data);
        }
        // The fiber's stack and register contexts are lifetime roots
        // registered at creation; the collector scans the one that is live for
        // the current phase. The resumer's native frames are published around
        // each outermost switch (below).
        let first_start = !(*ptr).started;
        let kind = (*ptr).kind;
        (*ptr).started = true;
        (*ptr).sent = value;
        (*ptr).await_yield = false;
        (*ptr).running = true;
        (*ptr).fast_plain_ready = false;
        (*ptr).fast_resumed = false;
        // Generator finalization must resume the fiber on the thread that owns
        // its saved context; record this thread as the driver and seed the
        // fast-path TLS cache for subsequent started resumes.
        let drive_token = crate::heap::current_gc_token();
        CALL_GC_TOKEN.with(|cell| cell.set(drive_token));
        (*ptr).drive_token.store(drive_token, Ordering::Relaxed);
        // Save the resumer's await-chain depth and install the callee's. A
        // fresh fiber starts at the resumer's depth (it is being awaited),
        // while a scheduler-resumed task uses its own saved depth. Plain
        // generators do not participate in await-chain accounting.
        let resume_depth = if kind == FiberKind::Generator {
            0
        } else {
            let depth = AWAIT_DEPTH.with(Cell::get);
            let callee_depth = (*ptr).await_depth.max(depth);
            AWAIT_DEPTH.with(|cell| cell.set(callee_depth));
            depth
        };
        // Save the resumer's precise roots in the fiber object and install
        // this fiber's set (empty on the first resume, restored after a
        // suspension). The resumer's roots stay scannable there while its
        // native stack is inactive.
        (*ptr).caller_roots_ptr = roots::switch_to(&mut (*ptr).saved_roots);
        // Frame records follow the same split, except that CPython exposes a
        // single frame stack per thread: while the fiber runs, the resumer's
        // activations sit *below* the fiber's own. The chain is traversed
        // lazily through `frame_owner`, so no records move on resume/suspend.
        // `CURRENT` still names the resumer here; read it once for the owner
        // link, the nesting flag and the context restore below.
        let outer = CURRENT.with(Cell::get);
        let owner = if !outer.is_null() && outer != ptr {
            outer
        } else {
            std::ptr::null_mut()
        };
        let nested = !owner.is_null();
        (*ptr).frame_owner = owner;
        // While a fiber runs, the resumer's native frames are live but are
        // not on the stack the collector scans (its stack pointer is on the
        // fiber stack). Publish the live part of that stack - from this
        // resume frame up - for the duration of the switch. The bytes below
        // are returned frames whose stale tagged slots must not retain
        // objects. A nested resume keeps the outermost range: its caller is
        // another fiber whose stack is registered separately. Only an
        // outermost resume installs an auxiliary range, and the thread's
        // previous range is always empty when no fiber is active, so the
        // restore below clears it directly instead of saving four words on
        // every resume.
        if !nested {
            if let Some((low, high)) = crate::heap::native_stack_bounds_cached() {
                let sp = stack_pointer();
                let live_low = if sp > low && sp < high { sp } else { low };
                crate::heap::set_aux_stack(live_low, high, 0, 0);
            }
        }
        let previous_bounds = enter_fiber_bounds(ptr);
        CURRENT.with(|cell| cell.set(ptr));
        // Select the fiber's activation stack for the duration of the resume
        // (one TLS write, restored below), matching `CURRENT`'s lifetime.
        let previous_frames = exc::switch_frame_stack(&mut (*ptr).saved_frames);
        // CPython swaps `tstate->exc_info` to the fiber's own exception state
        // for the duration of a resume (`gi_exc_state`/`cr_exc_state`), and
        // parks the caller's stack behind it. Restore ours, park theirs. When
        // every handler stack (including this fiber's) is empty the swap is a
        // no-op, which keeps the common generator resume off exception state.
        let handlers_idle = exc::handlers_state_empty() && (*ptr).handled.is_empty();
        let fast_handlers = if handlers_idle {
            true
        } else {
            exc::enter_fiber_handlers(std::mem::take(&mut (*ptr).handled))
        };
        // From here the body mutates `saved_roots`; the concurrent marker must
        // use the owner thread's published snapshot instead of reading it.
        (*ptr).activate();
        // Resume: save the caller's continuation into `caller_ctx` and switch
        // to the fiber's `ctx` (the trampoline entry on first resume, the
        // suspension point afterwards).
        switch_to_fiber(ptr);
        if !nested {
            // Back on the resumer's stack: the normal stack scan covers it
            // again, so drop the auxiliary range before running any code that
            // could allocate (and therefore collect) here.
            crate::heap::set_aux_stack(0, 0, 0, 0);
        }
        CURRENT.with(|cell| cell.set(outer));
        exc::restore_frame_stack(previous_frames);
        restore_stack_bounds(previous_bounds);
        // The fiber suspended or finished: park its handler stack again and
        // make the caller's current.
        if handlers_idle {
            if !exc::handlers_state_empty() {
                (*ptr).handled = exc::leave_fiber_handlers(true);
            }
        } else {
            (*ptr).handled = exc::leave_fiber_handlers(fast_handlers);
        }
        if kind != FiberKind::Generator {
            AWAIT_DEPTH.with(|cell| cell.set(resume_depth));
        }
        // `suspend_switch`/`finish_switch` already cleared `running` before
        // switching back; clearing it again here only paid another store on
        // the per-yield path.
        // Generated entry wrappers release the creation buffer themselves
        // (via `note_creation_args`/`finish_creation_args_release`) as soon
        // as the values are copied into frame locals, so a weak reference
        // taken at the first `yield` sees the arguments released
        // (`test_contextlib.test_nokeepref`). This backstop covers entries
        // that never call the hook (native coroutine entry points, Rust test
        // bodies): by the time the first resume suspends or finishes their
        // arguments are no longer needed either.
        if first_start {
            (*ptr).args.clear();
            (*ptr).args_pending_release = false;
        }
        // The suspension/finish path restored the caller's stack bounds
        // before switching back.
        let done = (*ptr).done;
        if done {
            // The body is gone: release its parameters, frame and stack
            // bytes while the resumer's (safe) stack is current.
            (*ptr).release_finished_storage();
        } else {
            (*ptr).refresh_fast_ready();
        }
        done
    }
}

/// Whether a tagged value is a fiber object.
pub(crate) fn is_fiber(value: i64) -> bool {
    value::as_fiber(value).is_some()
}

/// Raw fiber payload behind a tagged value with one header check.
///
/// Mirrors [`value::fiber_raw`] without its extra accessor layers; called by
/// the iterator/`next`/delegation fast paths.
#[inline(always)]
pub(crate) fn fiber_ptr(value: i64) -> Option<*mut FiberState> {
    if value & value::TAG_MASK != value::TAG_HEAP {
        return None;
    }
    let addr = (value & !value::TAG_MASK) as usize;
    if addr == 0 {
        return None;
    }
    // SAFETY: tagged heap values produced by the runtime point at a live
    // `HydroObj` header owned by the caller's rooted value.
    let obj = unsafe { &mut *(addr as *mut value::HydroObj) };
    if obj.kind != value::KIND_FIBER {
        return None;
    }
    // SAFETY: `fast_ptr` caches the stable address of the boxed FiberState
    // for KIND_FIBER objects (set by `refresh_fast_fields` on allocation).
    Some(obj.fast_ptr as *mut FiberState)
}

/// Raw payload of a plain generator (`FiberKind::Generator`), or `None` for
/// any other value. One header lookup covers the object kind and fiber kind.
#[inline(always)]
pub(crate) fn generator_ptr(value: i64) -> Option<*mut FiberState> {
    let ptr = fiber_ptr(value)?;
    // SAFETY: `fiber_ptr` returned a live fiber payload.
    if unsafe { (*ptr).kind } == FiberKind::Generator {
        Some(ptr)
    } else {
        None
    }
}

pub(crate) fn kind(value: i64) -> Option<FiberKind> {
    value::as_fiber(value).map(|fiber| fiber.kind)
}

pub(crate) fn is_done(value: i64) -> bool {
    value::as_fiber(value)
        .map(|fiber| fiber.done)
        .unwrap_or(true)
}

/// `generator.gi_running` (also `coroutine.cr_running` and
/// `async_generator.ag_running`): whether the fiber is executing right now.
///
/// The flag is set by [`resume_raw`] before the context switch and cleared by
/// [`suspend_switch`]/[`finish_switch`] before switching back, so a generator
/// body observes `True` for itself and for every generator it is delegating
/// to, while callers outside the resume observe `False`.
pub(crate) fn is_running(value: i64) -> bool {
    value::as_fiber(value)
        .map(|fiber| fiber.running)
        .unwrap_or(false)
}

/// Marks a freshly created generator as a generator-based coroutine.
///
/// The runtime compiler creates the fiber when the function is called, so the
/// `@types.coroutine` marker on the function (CPython's
/// `CO_ITERABLE_COROUTINE` code flag) must be copied onto the fiber here: the
/// fiber keeps no function value. [`await_value`] accepts only marked
/// generators, exactly like CPython's `GET_AWAITABLE`.
pub(crate) fn mark_iterable_coroutine(value: i64) {
    if let Some(ptr) = fiber_ptr(value) {
        // SAFETY: `fiber_raw` returned a live fiber payload owned by the
        // calling thread; this runs before the fiber is ever resumed.
        unsafe { (*ptr).iterable_coroutine = true };
    }
}

/// Whether a function value carries the runtime's
/// `@types.coroutine`/`inspect.markcoroutinefunction` marker.
///
/// `types.coroutine` stores the code-free equivalent of CPython's
/// `CO_ITERABLE_COROUTINE`/`CO_COROUTINE` flag in the function's attribute
/// dictionary; fiber creation copies it for generator functions.
pub(crate) fn function_is_coroutine_marked(function: i64) -> bool {
    if value::function_attribute(function, COROUTINE_FUNCTION_MARKER).is_some_and(value::truthy) {
        return true;
    }
    // `types.coroutine` on a generator function rewrites the function's
    // `__code__` with CPython's `CO_ITERABLE_COROUTINE` bit instead of using
    // the attribute marker (so `inspect.iscoroutinefunction` stays False).
    // The derived fiber must still be awaitable, so accept that code flag too.
    value::function_materialised_code_flags(function)
        .is_some_and(|flags| flags & CO_ITERABLE_COROUTINE != 0)
}

/// Marker attribute `types.coroutine` writes (mirrors the inspect module's
/// `COROUTINE_FUNCTION_MARKER`).
const COROUTINE_FUNCTION_MARKER: &str = "__hydro_coroutine_function__";

/// CPython `CO_ITERABLE_COROUTINE`: set on a generator function's code by
/// `types.coroutine` to make the generators it produces awaitable.
const CO_ITERABLE_COROUTINE: u32 = 0x100;

/// `generator.gi_yieldfrom`: the iterator the generator is currently
/// delegating to, or `None`.
///
/// The delegate is recorded for the whole `yield from` expression, including
/// while the outer generator is suspended at a delegated `yield` and while a
/// `close()`/`throw()` runs the delegate's handlers. It returns to `None` when
/// the delegation finishes (normally or by propagation) and when the fiber is
/// finalised.
pub(crate) fn yieldfrom_value(value: i64) -> i64 {
    value::as_fiber(value)
        .map(|fiber| fiber.yieldfrom)
        .unwrap_or(NONE)
}

/// Native protocol method exposed by attribute lookup on a fiber.
///
/// Generators, coroutines and async generators answer `getattr`/`hasattr` for
/// their protocol methods (`close`, `send`, `throw`, `asend`, ...) exactly
/// like CPython's method descriptors; the returned bound method calls the same
/// dispatcher as the direct `receiver.method()` form. `None` means the name is
/// not one of those methods (data attributes such as `gi_frame` are handled by
/// the regular attribute path).
pub(crate) fn protocol_attr(value: i64, attr: &str) -> Option<i64> {
    has_protocol_attr(value, attr).then(|| value::bound_method_new(value, attr.to_string()))
}

/// Whether [`protocol_attr`] would find `attr` on `value`; allocation-free so
/// `hasattr` can answer without materialising a bound method.
pub(crate) fn has_protocol_attr(value: i64, attr: &str) -> bool {
    let Some(fiber) = value::as_fiber(value) else {
        return false;
    };
    // `copy`/`pickle` probe `__reduce_ex__`; CPython's fiber types expose it so
    // the probe raises `TypeError` instead of falling through to a copy error.
    let reduces = matches!(attr, "__reduce__" | "__reduce_ex__");
    match fiber.kind {
        FiberKind::Generator => {
            reduces || matches!(attr, "send" | "throw" | "close" | "__next__" | "__iter__")
        }
        FiberKind::Coroutine => reduces || matches!(attr, "send" | "throw" | "close"),
        FiberKind::AsyncGenerator => {
            reduces
                || matches!(
                    attr,
                    "asend" | "athrow" | "aclose" | "__anext__" | "__aiter__"
                )
        }
    }
}

/// `generator.gi_code`: the code object describing the generator body.
///
/// The fiber record keeps only the entry address and the bare definition
/// name; the rest of a CPython code object's metadata (filename, parameter
/// counts, `co_varnames`) belongs to the function value that created the
/// fiber and is not stored here. The returned object therefore describes the
/// truthful parts (name and generator/coroutine kind) and reports zero
/// parameter slots, exactly like the runtime's other derived code objects.
/// It is allocated on first access and cached so `g.gi_code` stays the same
/// object.
pub(crate) fn code_value(value: i64) -> i64 {
    let Some(ptr) = fiber_ptr(value) else {
        return NONE;
    };
    // SAFETY: `fiber_raw` returned a live fiber payload that stays reachable
    // through `value` for this call.
    unsafe {
        if (*ptr).code != NONE {
            return (*ptr).code;
        }
        let kind_flag = match (*ptr).kind {
            FiberKind::Generator => CO_GENERATOR,
            FiberKind::Coroutine => CO_COROUTINE,
            FiberKind::AsyncGenerator => CO_ASYNC_GENERATOR,
        };
        let name = (*ptr).name.clone();
        let code = value::code_new(value::CodeState {
            name: name.clone(),
            qualname: name,
            // The fiber does not own the source-file pointer; every generated
            // body reports the runtime's conventional pseudo-file.
            filename: "<hydro>".to_string(),
            first_line: 0,
            argcount: 0,
            posonlyargcount: 0,
            kwonlyargcount: 0,
            flags: CO_OPTIMIZED | CO_NEWLOCALS | kind_flag,
            nlocals: 0,
            varnames: Vec::new(),
            source: None,
            freevars: None,
            body: None,
        });
        // The fiber now owns the only reference; storing it makes the edge
        // visible to the collector (`trace`) before any later allocation.
        (*ptr).code = code;
        code
    }
}

/// `coroutine.cr_origin`: where the coroutine was created, innermost frame
/// first, or `None` when `sys.set_coroutine_origin_tracking_depth` was zero at
/// creation time.
///
/// The tuple is allocated on first access and cached so repeated reads share
/// identity; the cached value is a traced edge of the fiber.
pub(crate) fn origin_value(value: i64) -> i64 {
    let Some(ptr) = fiber_ptr(value) else {
        return NONE;
    };
    // SAFETY: `fiber_raw` returned a live fiber payload that stays reachable
    // through `value` for this call.
    unsafe {
        if (*ptr).origin_object != NONE {
            return (*ptr).origin_object;
        }
        let Some(origin) = (*ptr).origin.clone() else {
            return NONE;
        };
        let tuple = crate::core::trace::origin_tuple(&origin);
        (*ptr).origin_object = tuple;
        tuple
    }
}

/// Installs the creating function's code object on a generator/coroutine
/// fiber.
///
/// The fiber record stores no function value, so the identity of `gi_code`
/// (and flags such as `CO_ITERABLE_COROUTINE` set by `types.coroutine`) is
/// carried by the code object the creator attaches here. The edge becomes
/// visible to the collector through [`FiberState::trace`].
pub(crate) fn set_code(value: i64, code: i64) {
    let Some(ptr) = fiber_ptr(value) else {
        return;
    };
    // SAFETY: `fiber_raw` returned a live fiber payload reachable through
    // `value`; the code value is a tagged object the caller owns.
    unsafe { (*ptr).code = code };
}

/// Records the source file and definition line of the function that created
/// a generator/coroutine, so its pre-start `gi_frame`/`cr_frame` reports the
/// actual `f_code` metadata before the first resume.
pub(crate) fn set_unstarted_location(value: i64, file: String, first_line: u32) {
    let Some(ptr) = fiber_ptr(value) else {
        return;
    };
    // SAFETY: `fiber_raw` returned a live fiber payload reachable through
    // `value`; this runs before the fiber is resumed.
    unsafe {
        (*ptr).unstarted_file = Some(file);
        (*ptr).unstarted_line = first_line;
    }
}

/// The code object attached to a fiber, or [`NONE`] when none was recorded
/// yet (see [`set_code`]; [`code_value`] materialises a default on demand).
pub(crate) fn code(value: i64) -> i64 {
    value::as_fiber(value)
        .map(|fiber| fiber.code)
        .unwrap_or(NONE)
}

/// Depth from the top of `current`'s activation chain of `target`'s
/// outermost own activation.
///
/// Each fiber keeps its own activation vector; the resumer chain links them
/// through [`FiberState::frame_owner`]. Counting the frames from `current`
/// down to `target` gives the same depth the old spliced vector exposed, so
/// the generator frame remains addressable even while a nested helper or
/// fiber runs above it.
///
/// # Safety
///
/// `current` must point at the running fiber installed by [`resume_raw`], and
/// `target` must be `current` or one of its resumers.
unsafe fn running_frame_depth(current: *mut FiberState, target: *mut FiberState) -> Option<usize> {
    let mut node = current;
    let mut frames_above = 0usize;
    loop {
        if node == target {
            // SAFETY: caller contract; the vector is owned by a live fiber.
            let own = unsafe { &(*target).saved_frames }.len();
            if own == 0 {
                return None;
            }
            return Some(frames_above + own - 1);
        }
        // SAFETY: as above.
        frames_above += unsafe { &(*node).saved_frames }.len();
        let owner = unsafe { (*node).frame_owner };
        if owner.is_null() {
            return None;
        }
        node = owner;
    }
}

/// Materialises an activation frame of a suspended fiber: level 0 is the
/// fiber's own body, the following ones are the bodies it awaits directly.
///
/// While a fiber is suspended, its own activations live in its
/// `saved_frames` vector; `exc::frame_at` reads the running fiber's vector
/// unless `CURRENT` names another fiber. The override below covers only the
/// native materialisation (which allocates no Hydro object), so no safepoint
/// or collector can observe the temporary context.
///
/// # Safety
///
/// `ptr` must point at a live fiber that is not running.
unsafe fn suspended_frame(
    ptr: *mut FiberState,
    level: usize,
) -> Option<std::sync::Arc<exc::FrameData>> {
    // SAFETY: caller contract.
    let depth = unsafe { &(*ptr).saved_frames }
        .len()
        .checked_sub(level + 1)?;
    let previous = CURRENT.with(Cell::get);
    let previous_bounds = enter_fiber_bounds(ptr);
    let previous_frames = exc::switch_frame_stack(&mut (*ptr).saved_frames);
    CURRENT.with(|cell| cell.set(ptr));
    let data = exc::frame_at(depth);
    CURRENT.with(|cell| cell.set(previous));
    exc::restore_frame_stack(previous_frames);
    restore_stack_bounds(previous_bounds);
    data
}

/// `coroutine.cr_await`: what the suspended coroutine is waiting for.
///
/// A directly awaited body has no coroutine object (see [`run_inline`]). While
/// the coroutine is suspended, each such body is described by a namespace with
/// the attributes CPython's introspection reads (`cr_frame`, `cr_await`, ...).
pub(crate) fn awaited_value(value: i64) -> i64 {
    let Some(ptr) = fiber_ptr(value) else {
        return NONE;
    };
    let (idle, awaiting, frames) = {
        // SAFETY: `fiber_ptr` returned a live payload kept alive by `value`.
        let state = unsafe { &*ptr };
        (
            state.started && !state.running && !state.done,
            state.awaiting,
            state.saved_frames.len(),
        )
    };
    if !idle {
        return awaiting;
    }
    let roots = crate::heap::root_values(&[value]);
    let mut awaited = awaiting;
    for level in (1..frames).rev() {
        // SAFETY: the fiber is live and not running.
        let Some(data) = (unsafe { suspended_frame(ptr, level) }) else {
            break;
        };
        // SAFETY: as above.
        unsafe { (*ptr).remember_exposed_frame(&data) };
        let frame = value::frame_new(data);
        crate::heap::root_values(&[frame]);
        let code = exc::frame_attr(frame, "f_code").unwrap_or(NONE);
        crate::heap::root_values(&[code]);
        let name = crate::core::methods::getattr(code, b"co_name".as_ptr(), 7);
        crate::heap::root_values(&[name]);
        awaited = value::namespace_new(vec![
            ("__name__".to_string(), name),
            ("cr_await".to_string(), awaited),
            ("cr_code".to_string(), code),
            ("cr_frame".to_string(), frame),
            ("cr_running".to_string(), value::FALSE),
            ("cr_suspended".to_string(), value::TRUE),
        ]);
        crate::heap::root_values(&[awaited]);
    }
    crate::heap::release_roots(roots);
    awaited
}

/// `generator.gi_frame`: the generator's activation frame, or `None` once the
/// body has finished.
///
/// This is the real activation record while the body is suspended or running
/// (`f_locals` sees the fiber's precise slots, and `f_back` is the caller
/// while the generator runs; CPython detaches the caller link when the
/// generator yields, and this chain mirrors that because a suspended fiber
/// keeps only its own activations). A generator that has never been resumed
/// has no activation record yet, so a stand-in frame with no caller is
/// materialised for it: CPython allocates the frame at creation time, and
/// `gi_frame.f_back is None` / `gi_frame.clear()` must already work.
pub(crate) fn frame_value(value: i64) -> i64 {
    let Some(ptr) = fiber_ptr(value) else {
        return NONE;
    };
    // SAFETY: `fiber_raw` returned a live fiber payload that stays reachable
    // through `value` for this call.
    unsafe {
        if (*ptr).done {
            return NONE;
        }
        if !(*ptr).started {
            return (*ptr).unstarted_frame_object();
        }
        let data = match current_ptr() {
            Some(current) => match running_frame_depth(current, ptr) {
                Some(depth) => exc::frame_at(depth),
                None if !(*ptr).running => suspended_frame(ptr, 0),
                // A running fiber that is not on this thread's resume chain
                // cannot be reached; a suspended one is handled above.
                None => None,
            },
            None if !(*ptr).running => suspended_frame(ptr, 0),
            None => None,
        };
        match data {
            Some(data) => {
                (*ptr).remember_exposed_frame(&data);
                value::frame_new(data)
            }
            None => NONE,
        }
    }
}

pub(crate) fn has_error(value: i64) -> bool {
    value::as_fiber(value)
        .map(|fiber| fiber.error != NONE)
        .unwrap_or(false)
}

pub(crate) fn finish_sequence(value: i64) -> u64 {
    value::as_fiber(value)
        .map(|fiber| fiber.finish_seq)
        .unwrap_or(0)
}

/// The return value of a finished fiber (ignores a pending error).
pub(crate) fn result_value(value: i64) -> i64 {
    value::as_fiber(value)
        .map(|fiber| fiber.result)
        .unwrap_or(NONE)
}

/// Re-raises the exception captured by a live fiber payload and returns
/// `None`.
///
/// # Safety
///
/// `ptr` must point at a live fiber owned by the calling thread.
unsafe fn raise_fiber_error(ptr: *mut FiberState) -> i64 {
    // SAFETY: caller contract.
    unsafe {
        let error = (*ptr).error;
        if error == NONE {
            return NONE;
        }
        exc::raise_value_unchained(error);
        // A plain generator delivers its captured exception exactly once:
        // CPython clears the frame when the body raises, so a later `next()`
        // or `send()` reports `StopIteration` instead of resurrecting the old
        // exception. Tasks and async generators keep the error on the fiber
        // because `Task.result()`/`await` may report it again.
        if (*ptr).kind == FiberKind::Generator {
            (*ptr).error = NONE;
        }
    }
    NONE
}

/// Re-raises the exception a fiber captured and returns `None`.
///
/// The exception was raised inside the fiber and already carries the context
/// the generator body gave it. Propagating it to the resumer is CPython's
/// `_PyErr_Restore`, which never chains to the resumer's handled exception.
pub(crate) fn raise_error(value: i64) -> i64 {
    let Some(ptr) = fiber_ptr(value) else {
        return NONE;
    };
    // SAFETY: `fiber_raw` returned the address of a live fiber payload that
    // stays reachable through `value` for this call.
    unsafe { raise_fiber_error(ptr) }
}

/// Re-raises the captured exception of a known live fiber payload.
///
/// # Safety
///
/// `ptr` must point at a live fiber owned by the calling thread.
#[inline]
pub(crate) unsafe fn raise_error_raw(ptr: *mut FiberState) {
    // SAFETY: caller contract.
    unsafe {
        let _ = raise_fiber_error(ptr);
    }
}

/// Finishes an accomplished fiber: its result, or the captured exception
/// re-raised into the caller.
pub(crate) fn finish_value(value: i64) -> i64 {
    if has_error(value) {
        return raise_error(value);
    }
    result_value(value)
}

/// The value passed to the last `hydro_yield`.
pub(crate) fn yielded_value(value: i64) -> i64 {
    value::as_fiber(value)
        .map(|fiber| fiber.yielded)
        .unwrap_or(NONE)
}

/// Tagged value of the fiber running on this thread, if any.
pub(crate) fn current_value() -> Option<i64> {
    if CURRENT.with(Cell::get).is_null() {
        None
    } else {
        Some(NONE)
    }
}

/// Private stack bounds of the fiber running on this thread, if any.
#[inline]
pub(crate) fn current_stack_bounds() -> Option<(usize, usize)> {
    current_ptr().map(|ptr| unsafe { ((*ptr).stack.low(), (*ptr).stack.high()) })
}

#[inline(always)]
pub(crate) fn current_ptr() -> Option<*mut FiberState> {
    let ptr = CURRENT.with(Cell::get);
    if ptr.is_null() {
        None
    } else {
        Some(ptr)
    }
}

/// Records the tagged handle of the fiber object `ptr` before it runs.
///
/// `tagged` must be the registered heap handle of that same fiber. The resume
/// helpers call this for every fiber they drive, so the collector can keep the
/// executing cell alive even when the handle lives only in a native local.
fn note_self_handle(ptr: *mut FiberState, tagged: i64) {
    debug_assert_eq!(
        tagged & value::TAG_MASK,
        value::TAG_HEAP,
        "fiber handle is not tagged"
    );
    // SAFETY: `ptr` names a live fiber payload and `tagged` is a registered
    // handle to that same object, kept alive by the caller for the resume.
    unsafe { (*ptr).self_tag = tagged };
}

/// Parked caller root sets and tagged handles of the fibers executing on this
/// thread, innermost first.
///
/// A fiber runs on its own native stack, so the resumer's precise frames are
/// inactive while it runs: they are not part of the active root set
/// ([`roots::snapshot_current`] sees only the running context), and the fiber
/// object itself is normally reachable *only* from them (the resumer's frame
/// holds the generator it resumed). A collection inside a fiber must therefore
/// mark both explicitly, otherwise the running fiber — the cell owning the
/// very native stack the collector is executing on — can be swept mid-resume.
///
/// The returned pointers name the resumer root sets of the running fiber
/// chain; they stay valid until the innermost resume returns, which cannot
/// happen while the collector runs on this thread. Only the owning thread may
/// call this.
pub(crate) fn running_fiber_roots() -> (Vec<*const SavedRoots>, Vec<i64>) {
    let mut sets: Vec<*const SavedRoots> = Vec::new();
    let mut handles: Vec<i64> = Vec::new();
    let current = CURRENT.with(Cell::get);
    if current.is_null() {
        return (sets, handles);
    }
    let mut current = current;
    // The chain of *running* fibers: the innermost first, then the resumer of
    // each nested resume. `frame_owner` is non-null exactly while another
    // fiber is blocked in `resume_raw` below this one; a fiber resumed from the
    // thread's own stack terminates the chain.
    for _ in 0..(1usize << 20) {
        // SAFETY: every pointer in the chain names a running fiber on this
        // thread. `resume_raw` keeps the resumer alive for the whole switch and
        // clears `frame_owner` before suspending, so a null terminates the
        // walk.
        unsafe {
            if (*current).self_tag != NONE {
                handles.push((*current).self_tag);
            }
            let caller = (*current).caller_roots_ptr;
            if !caller.is_null() {
                sets.push(caller);
            } else {
                // Defensive fallback: `switch_to` returns the main context's
                // root-set pointer directly, so this is only reached if a
                // caller installed a null selection; publish the thread's
                // main root set explicitly.
                sets.push(crate::gc::roots::thread_roots_ptr());
            }
            let owner = (*current).frame_owner;
            if owner.is_null() {
                break;
            }
            current = owner;
        }
    }
    (sets, handles)
}

/// Re-raises an exception injected at the fiber's suspension point.
///
/// CPython's `gen_send_ex2` swaps to the generator's exception state and calls
/// `_PyErr_ChainStackItem`, which chains only to the *generator's* handled
/// exception (usually none), never to the caller's. Identity is preserved
/// whenever no context has to be attached.
fn raise_detached(error: i64) -> i64 {
    let token = crate::heap::root_values(&[error]);
    exc::raise_injected(error, exc::handled_own());
    crate::heap::release_roots(token);
    NONE
}

/// Takes the exception queued by `throw()`/`close()` or by cancellation.
/// `injected` wins: an explicit `throw`/`close` is delivered before a
/// cancellation request queued while the fiber was suspended.
fn take_suspension_raise(ptr: *mut FiberState) -> Option<i64> {
    // SAFETY: `ptr` is a live fiber.
    unsafe {
        if (*ptr).injected.is_some() {
            return (*ptr).injected.take();
        }
        if (*ptr).pending_raise.is_some() {
            return (*ptr).pending_raise.take();
        }
        None
    }
}

/// Suspends the running fiber with an optional wait request. Returns `None`
/// once the fiber is resumed.
pub(crate) fn suspend_current(request: Option<WaitRequest>) -> i64 {
    let Some(ptr) = current_ptr() else {
        return exc::raise_with_message(
            RUNTIME_ERROR,
            "cannot suspend outside of a coroutine or generator",
        );
    };
    // SAFETY: `ptr` is the running fiber installed by `resume_raw`.
    unsafe {
        (*ptr).request = request;
        (*ptr).await_yield = false;
        EAGER_RESUME.with(|cell| cell.set(false));
        suspend_switch(ptr);
        // The driver resumed this helper: its `await` is already serviced.
        EAGER_RESUME.with(|cell| cell.set(true));
        if let Some(error) = take_suspension_raise(ptr) {
            return raise_detached(error);
        }
    }
    NONE
}

/// Consumes the "an eager native await just completed" marker.
///
/// See the [`EAGER_RESUME`] thread-local; the flag never survives more than
/// the await it belongs to.
fn take_eager_resume() -> bool {
    EAGER_RESUME.with(|cell| cell.replace(false))
}

/// `hydro_yield`: stores `value` as the yielded value and suspends the running
/// generator. Outside a running generator this raises `RuntimeError`.
#[inline]
pub(crate) fn yield_value(value: i64) -> i64 {
    let Some(ptr) = current_ptr() else {
        return yield_outside_runtime().0;
    };
    // SAFETY: `ptr` is the running fiber installed by `resume_raw`.
    if unsafe { (*ptr).kind } == FiberKind::Generator {
        let sent = unsafe { yield_generator_ptr(ptr, value) };
        if sent == YIELD_ERROR {
            NONE
        } else {
            sent
        }
    } else {
        yield_value_slow(ptr, value).0
    }
}

/// Variant for generated code: returns [`YIELD_ERROR`] on the exceptional
/// path so the caller can branch without a second pending-state query.
#[inline(always)]
pub(crate) fn yield_value_checked(value: i64) -> i64 {
    let Some(ptr) = current_ptr() else {
        yield_outside_runtime();
        return YIELD_ERROR;
    };
    // SAFETY: `ptr` is the running fiber installed by `resume_raw`.
    if unsafe { (*ptr).kind } == FiberKind::Generator {
        unsafe { yield_generator_ptr(ptr, value) }
    } else {
        let (sent, failed) = yield_value_slow(ptr, value);
        if failed {
            YIELD_ERROR
        } else {
            sent
        }
    }
}

/// Suspends a known running plain generator with `value` and returns the next
/// sent value plus whether the suspension point raised.
///
/// The caller already holds the running fiber pointer and knows its kind, so
/// this skips the thread-local `CURRENT` lookup and kind dispatch; `yield from`
/// uses it directly per delegated item.
#[inline(always)]
unsafe fn yield_generator_ptr(ptr: *mut FiberState, value: i64) -> i64 {
    // SAFETY: `ptr` is the running generator installed by `resume_raw`.
    unsafe {
        // Suspending a generator is a Python `return` from the frame's point
        // of view: profile/trace hooks see the yielded value. Skip the call
        // entirely while no hook is installed on this thread.
        if hooks_active_fast() {
            crate::core::trace::suspend_event(value);
        }
        if (*ptr).fast_resumed {
            // A fast resume guarantees no injected exception, pending
            // cancellation, close delivery or pending exception when the body
            // reaches a yield, so the hot suspension skips the probe.
            debug_assert!(!exc::pending());
            (*ptr).yielded = value;
            debug_assert!((*ptr).request.is_none());
            suspend_switch_generator(ptr);
            // Resumed by the lean path (`fast_resumed` set again): nothing
            // was injected. A slow resume (`close()`, `throw()`, task
            // cancellation) clears the flag and may carry an injected
            // exception, which must fall through to the delivery below.
            if (*ptr).fast_resumed {
                (*ptr).fast_resumed = false;
                return (*ptr).sent;
            }
            return yield_resumed_slow(ptr);
        }
        if exc::pending() {
            // A pending exception (e.g. an ignored `GeneratorExit`) finishes
            // this suspension as failed without clearing the pending slot.
            return YIELD_ERROR;
        }
        (*ptr).yielded = value;
        // A plain generator never carries a native wait request (those are
        // installed only by the coroutine/task suspension paths), so the wait
        // enum stays empty without a per-yield branch.
        debug_assert!((*ptr).request.is_none());
        suspend_switch_generator(ptr);
        yield_resumed_slow(ptr)
    }
}

/// Tail of a generator suspension that was resumed through the full path:
/// delivers an injected exception, rejects a yield while closing, and returns
/// the sent value.
///
/// # Safety
///
/// `ptr` must be the running generator just switched back into.
#[inline(always)]
unsafe fn yield_resumed_slow(ptr: *mut FiberState) -> i64 {
    // SAFETY: caller contract.
    unsafe {
        // An exception thrown, injected by `close()` or queued by task
        // cancellation is raised at the suspension point, so codegen routes
        // it through the generator's handlers and `finally` blocks.
        if (*ptr).injected.is_some() || (*ptr).pending_raise.is_some() {
            if let Some(injected) = take_suspension_raise(ptr) {
                raise_detached(injected);
                return YIELD_ERROR;
            }
        }
        // `close()` resumed this generator after injecting `GeneratorExit`;
        // a further yield means the body ignored it.
        if (*ptr).closing {
            exc::raise_with_message(RUNTIME_ERROR, "generator ignored GeneratorExit");
            return YIELD_ERROR;
        }
        // The value passed to the resume that continued this generator.
        (*ptr).sent
    }
}

/// Cold path for `yield` in a coroutine/async generator or outside a running
/// fiber: preserves the existing wording and await-chain suspension.
#[cold]
#[inline(never)]
fn yield_outside_runtime() -> (i64, bool) {
    (
        exc::raise_with_message(RUNTIME_ERROR, "'yield' outside of a generator"),
        true,
    )
}

#[cold]
#[inline(never)]
fn yield_value_slow(ptr: *mut FiberState, value: i64) -> (i64, bool) {
    // SAFETY: `ptr` is the running fiber installed by `resume_raw`.
    let kind = unsafe { (*ptr).kind };
    if !matches!(kind, FiberKind::Generator | FiberKind::AsyncGenerator) {
        return yield_outside_runtime();
    }
    unsafe {
        // Suspending a generator is a Python `return` from the frame's point
        // of view: profile/trace hooks see the yielded value.
        if hooks_active_fast() {
            crate::core::trace::suspend_event(value);
        }
        if exc::pending() {
            // `aclose()` injected GeneratorExit at the suspension point and
            // the body ignored it, reaching another `yield` instead of
            // unwinding. CPython reports that from the close, not by letting
            // the pending exception finish the body.
            if kind == FiberKind::AsyncGenerator && (*ptr).closing {
                exc::raise_with_message(RUNTIME_ERROR, "async generator ignored GeneratorExit");
            }
            return (NONE, true);
        }
        (*ptr).yielded = value;
        if (*ptr).request.is_some() {
            (*ptr).request = None;
        }
        (*ptr).await_yield = false;
        suspend_switch(ptr);
        // An exception thrown, injected by `close()` or queued by task
        // cancellation is raised at the suspension point, so codegen routes
        // it through the generator's handlers and `finally` blocks.
        if let Some(injected) = take_suspension_raise(ptr) {
            raise_detached(injected);
            return (NONE, true);
        }
        // `close()` resumed this generator after injecting `GeneratorExit`;
        // a further yield means the body ignored it.
        if (*ptr).closing {
            exc::raise_with_message(RUNTIME_ERROR, "generator ignored GeneratorExit");
            return (NONE, true);
        }
        // The value passed to the resume that continued this generator.
        ((*ptr).sent, false)
    }
}

/// Suspends the running fiber with a value yielded by an `await`ed
/// generator-based coroutine.
///
/// The fiber is a coroutine (or an async generator, when the await happens in
/// an `async def` with `yield`), so the suspension is not an own `yield`: it
/// is recorded in [`FiberState::await_yield`] so the async-generator method
/// awaitables can tell it from the body's own `yield`. Returns the value the
/// driver sends into the next resume, or `None` when no fiber is running (the
/// caller then falls back to eager driving). An exception injected by
/// `throw()`/`close()` is re-raised at the suspension point and reported
/// through the pending slot.
pub(crate) fn await_yield(value: i64) -> Option<i64> {
    let ptr = current_ptr()?;
    // SAFETY: `ptr` is the running fiber installed by `resume_raw`.
    unsafe {
        (*ptr).await_yield = true;
        (*ptr).yielded = value;
        (*ptr).request = None;
        suspend_switch(ptr);
        if let Some(injected) = take_suspension_raise(ptr) {
            raise_detached(injected);
            return Some(NONE);
        }
        (*ptr).await_yield = false;
        Some((*ptr).sent)
    }
}

/// Whether a generator has been resumed at least once.
pub(crate) fn is_started(value: i64) -> bool {
    value::as_fiber(value)
        .map(|fiber| fiber.started)
        .unwrap_or(false)
}

/// Notes that the entry wrapper's `argv` is the running fiber's creation
/// buffer, so the target prologue may release it.
///
/// The wrapper calls this *before* loading the arguments (it cannot clear the
/// buffer first: `argv` points into it). A nested wrapper call receives a
/// different buffer and leaves the fiber untouched. The buffer is freed later
/// by [`finish_creation_args_release`], once the target has copied the values
/// into frame locals; CPython's generator frame holds the parameter values
/// only in its locals, so an argument rebound by the body must be collectible
/// during the first resume (`test_contextlib.test_nokeepref`).
pub(crate) fn note_creation_args(argv: *const i64) {
    let Some(ptr) = current_ptr() else {
        return;
    };
    if argv.is_null() {
        return;
    }
    // SAFETY: `CURRENT` names the running fiber; the vector is not borrowed
    // elsewhere while the wrapper runs (the trampoline's raw pointer is only
    // read before the entry call).
    unsafe {
        if !(*ptr).args.is_empty() && (*ptr).args.as_ptr() == argv {
            (*ptr).args_pending_release = true;
        }
    }
}

/// Releases the running fiber's creation buffer once the target prologue has
/// copied the entry arguments into frame locals.
///
/// A no-op unless the entry wrapper announced the buffer; the call carries no
/// argument values, so it cannot force the parameter values to be spilled
/// where the conservative stack scan would keep them alive.
pub(crate) fn finish_creation_args_release() {
    let Some(ptr) = current_ptr() else {
        return;
    };
    // SAFETY: `CURRENT` names the running fiber.
    unsafe {
        if (*ptr).args_pending_release {
            (*ptr).args_pending_release = false;
            (*ptr).args.clear();
        }
    }
}

/// Result of stepping a fiber once without materialising the normal-completion
/// `StopIteration` exception.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoroutineStep {
    /// The body suspended and yielded this value.
    Yielded(i64),
    /// The body returned normally with this value.
    Finished(i64),
    /// The step failed; the pending exception slot is set.
    Raised,
}

/// Classifies the outcome of a completed [`resume_raw`] on `ptr`.
///
/// # Safety
///
/// `ptr` must point at a live fiber owned by the calling thread.
unsafe fn step_after_resume(ptr: *mut FiberState) -> CoroutineStep {
    // SAFETY: caller contract.
    unsafe {
        if (*ptr).error != NONE {
            raise_fiber_error(ptr);
            return CoroutineStep::Raised;
        }
        if (*ptr).done {
            return CoroutineStep::Finished((*ptr).result);
        }
        CoroutineStep::Yielded((*ptr).yielded)
    }
}

/// The `send()` half of [`CoroutineStep`], including the shared generator /
/// coroutine validation.
///
/// # Safety
///
/// `ptr` must point at a live fiber owned by the calling thread.
unsafe fn send_ptr(ptr: *mut FiberState, value: i64) -> CoroutineStep {
    // SAFETY: caller contract.
    unsafe {
        if (*ptr).done {
            // A finished coroutine refuses every further resume (CPython's
            // `coro.send` raises instead of reporting `StopIteration`), while
            // a generator reports its bare `StopIteration`.
            if (*ptr).kind == FiberKind::Coroutine {
                exc::raise_with_message(RUNTIME_ERROR, "cannot reuse already awaited coroutine");
            } else {
                exc::raise_with_message(STOP_ITERATION, "");
            }
            return CoroutineStep::Raised;
        }
        if !(*ptr).started && value != NONE {
            let message = if (*ptr).kind == FiberKind::Coroutine {
                "can't send non-None value to a just-started coroutine"
            } else {
                "can't send non-None value to a just-started generator"
            };
            exc::raise_with_message(TYPE_ERROR, message);
            return CoroutineStep::Raised;
        }
        resume_raw(ptr, value);
        step_after_resume(ptr)
    }
}

/// The checked `send()` step: validates the fiber handle, records its
/// self-handle, rejects a re-entrant resume and steps with `value`.
#[inline]
fn resume_send_step(generator: i64, value: i64) -> CoroutineStep {
    let Some(ptr) = fiber_ptr(generator) else {
        exc::raise_with_message(TYPE_ERROR, "send() requires a generator object");
        return CoroutineStep::Raised;
    };
    note_self_handle(ptr, generator);
    if reject_when_running(ptr) {
        return CoroutineStep::Raised;
    }
    // SAFETY: `fiber_raw` returned a live fiber payload.
    unsafe { send_ptr(ptr, value) }
}

/// Normalises the argument of `throw()`: an exception class is instantiated
/// with no arguments and a non-instance result becomes the dedicated
/// `TypeError`, while a `BaseException` instance passes through unchanged.
///
/// Returns `None` with a pending exception for any other value.
fn normalize_thrown_exception(exception: i64) -> Option<i64> {
    // `gen.throw(MyError)` instantiates the class with no arguments, exactly
    // like CPython's `gen_throw`; the instance path stays untouched.
    if exc::is_exception_class(exception) {
        let instance = crate::core::builtins::call(exception, 0, std::ptr::null());
        if exc::pending() {
            return None;
        }
        if value::exception_data(instance).is_none() {
            // A class constructor that returns a non-exception object is a
            // broken exception class: CPython reports it as a TypeError and
            // throws *that* into the generator.
            Some(detached_exception(
                TYPE_ERROR,
                "should have returned an instance of BaseException",
            ))
        } else {
            Some(instance)
        }
    } else if value::exception_data(exception).is_some() {
        Some(exception)
    } else {
        let type_name = if value::as_class(exception).is_some() {
            "type".to_string()
        } else {
            value::type_name_of(exception)
        };
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "exceptions must be classes or instances deriving from BaseException, not {type_name}"
            ),
        );
        None
    }
}

/// The `throw()` half of [`CoroutineStep`] after the exception argument has
/// been normalised.
///
/// # Safety
///
/// `ptr` must point at a live fiber owned by the calling thread.
unsafe fn throw_ptr(ptr: *mut FiberState, exception: i64) -> CoroutineStep {
    // SAFETY: caller contract.
    unsafe {
        if (*ptr).done {
            // CPython's `gen_send_ex` on a finished frame restores the thrown
            // exception unchanged; no return value is manufactured.
            exc::raise_value_unchained(exception);
            return CoroutineStep::Raised;
        }
        if !(*ptr).started {
            // Throwing into a just-started generator raises the exception
            // without running the body and closes the generator. The
            // generator's own exception state is empty, so the value keeps
            // its (absent) context.
            (*ptr).done = true;
            (*ptr).finish_seq = next_finish_seq();
            (*ptr).release_finished_storage();
            exc::raise_value_unchained(exception);
            return CoroutineStep::Raised;
        }
        (*ptr).injected = Some(exception);
        (*ptr).refresh_fast_ready();
        resume_raw(ptr, NONE);
        step_after_resume(ptr)
    }
}

/// The checked `throw()` step: validates the fiber handle, records its
/// self-handle, rejects a re-entrant resume, normalises the exception argument
/// and steps with it.
fn resume_throw_step(generator: i64, exception: i64) -> CoroutineStep {
    let Some(ptr) = fiber_ptr(generator) else {
        exc::raise_with_message(TYPE_ERROR, "throw() requires a generator object");
        return CoroutineStep::Raised;
    };
    note_self_handle(ptr, generator);
    if reject_when_running(ptr) {
        return CoroutineStep::Raised;
    }
    let Some(exception) = normalize_thrown_exception(exception) else {
        return CoroutineStep::Raised;
    };
    // SAFETY: `fiber_raw` returned a live fiber payload.
    unsafe { throw_ptr(ptr, exception) }
}

/// Steps a coroutine fiber once without allocating the normal-completion
/// `StopIteration`.
///
/// With `exc_value == NONE` the step behaves like `send(coro, None)`; any
/// other value behaves like `throw(coro, exc_value)` (including class
/// instantiation and validation). The differences are only in the outcome
/// representation: a body that returns normally yields `Finished(result)`
/// directly, while every error leaves the pending exception slot set and
/// returns `Raised`.
#[inline]
pub(crate) fn resume_coroutine_step(coro: i64, exc_value: i64) -> CoroutineStep {
    if exc_value == NONE {
        resume_send_step(coro, NONE)
    } else {
        resume_throw_step(coro, exc_value)
    }
}

/// `generator.send(value)`.
///
/// A just-started generator only accepts `None`; any other value is a
/// `TypeError`, mirroring CPython. Resuming returns the next yielded value or
/// raises `StopIteration` when the body finishes. An exception raised by the
/// body propagates unchanged.
pub(crate) fn send_value(generator: i64, value: i64) -> i64 {
    match resume_send_step(generator, value) {
        CoroutineStep::Yielded(item) => item,
        // The resume that finished the body returns its value through
        // `StopIteration.value` (`_PyGen_SetStopIterationValue`).
        CoroutineStep::Finished(result) => exc::raise_stop_iteration(result),
        CoroutineStep::Raised => NONE,
    }
}

/// `generator.throw(exception)`: raises `exception` at the suspension point.
///
/// Mirrors CPython's `_gen_throw`: an exception class is instantiated with no
/// arguments (and a constructor that returns something other than a
/// `BaseException` instance reports `should have returned an instance of
/// BaseException`), while an exception instance is delivered unchanged. Any
/// other value is rejected without touching the generator. Only the
/// single-argument form is supported.
pub(crate) fn throw_value(generator: i64, exception: i64) -> i64 {
    match resume_throw_step(generator, exception) {
        CoroutineStep::Yielded(item) => item,
        CoroutineStep::Finished(result) => {
            // The body finished while handling the thrown exception: its
            // return value travels in `StopIteration.value` exactly once
            // (`_PyGen_SetStopIterationValue`). The frame is cleared now, so a
            // later `next()`/`send()` reports a bare `StopIteration` instead
            // of repeating the value.
            if let Some(ptr) = fiber_ptr(generator) {
                // SAFETY: `fiber_raw` returned a live fiber payload.
                let result = unsafe { std::mem::replace(&mut (*ptr).result, NONE) };
                return exc::raise_stop_iteration(result);
            }
            exc::raise_stop_iteration(result)
        }
        CoroutineStep::Raised => NONE,
    }
}

thread_local! {
    /// Nesting depth of generator/coroutine close operations on this thread.
    /// Only the outermost close triggers the follow-up collection that
    /// finalizes generators dropped by the cleared frame; a delegate closed
    /// from inside a running body waits for the outer close to finish.
    static CLOSE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Tracks one close scope and restores the nesting depth on every return.
struct CloseScope {
    outermost: bool,
}

impl CloseScope {
    fn enter() -> Self {
        let outermost = CLOSE_DEPTH.with(|depth| {
            let current = depth.get();
            depth.set(current + 1);
            current == 0
        });
        Self { outermost }
    }
}

impl Drop for CloseScope {
    fn drop(&mut self) {
        CLOSE_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Roots `extra` and the generator itself while the close-triggered
/// collection runs, then finalizes the generators the closed frame dropped.
///
/// The generator is rooted so a collection inside `close()` cannot reclaim
/// the cell while the caller still holds it; `extra` is the return value or
/// pending error that must survive until `close()` returns or raises it.
fn collect_dropped_after_close(generator: i64, extra: i64) {
    let roots = crate::heap::root_values(&[generator, extra]);
    crate::heap::collect_after_close();
    crate::heap::release_roots(roots);
}

/// `generator.close()`: runs the generator's `finally` blocks by raising
/// `GeneratorExit` at its suspension point.
pub(crate) fn close_value(generator: i64) -> i64 {
    let scope = CloseScope::enter();
    close_value_inner(generator, scope.outermost)
}

/// Shared body of [`close_value`]. `collect_dropped` is true only for the
/// outermost explicit close (never for a collector finalizer, which calls
/// this through [`finalize_unreachable`] while a finalizer drain is running).
fn close_value_inner(generator: i64, collect_dropped: bool) -> i64 {
    let Some(ptr) = fiber_ptr(generator) else {
        return exc::raise_with_message(TYPE_ERROR, "close() requires a generator object");
    };
    note_self_handle(ptr, generator);
    if reject_when_running(ptr) {
        return NONE;
    }
    // SAFETY: `fiber_raw` returned a live fiber payload.
    unsafe {
        if (*ptr).done {
            return NONE;
        }
        if !(*ptr).started {
            // A generator whose body never ran has no `finally` to run, but
            // its parameters are still owned by the fiber: release them (and
            // the stand-in frame) exactly like a finished body.
            (*ptr).done = true;
            (*ptr).finish_seq = next_finish_seq();
            (*ptr).release_finished_storage();
            if collect_dropped {
                collect_dropped_after_close(generator, NONE);
            }
            return NONE;
        }
        exc::raise_with_message(exc::GENERATOR_EXIT, "");
        let exit = exc::pending_value();
        let _ = exc::clear();
        (*ptr).injected = Some(exit);
        (*ptr).closing = true;
        (*ptr).refresh_fast_ready();
        resume_raw(ptr, NONE);
        let error = std::mem::replace(&mut (*ptr).error, NONE);
        if error != NONE {
            (*ptr).closing = false;
            let tag = value::exception_data(error).map(|data| data.tag);
            if tag == Some(exc::GENERATOR_EXIT) {
                // The injected GeneratorExit propagated out of the body:
                // this is the normal `close()` outcome.
                if collect_dropped {
                    collect_dropped_after_close(generator, NONE);
                }
                return NONE;
            }
            if collect_dropped {
                collect_dropped_after_close(generator, error);
            }
            exc::raise_value_unchained(error);
            return NONE;
        }
        if (*ptr).done {
            (*ptr).closing = false;
            // A body that caught the injected GeneratorExit and returned
            // hands its return value back through `close()` (CPython's
            // `gen_close` fetches it from the `StopIteration` `gen_send_ex`
            // raised). The frame is cleared, so the value is consumed here.
            let result = std::mem::replace(&mut (*ptr).result, NONE);
            if collect_dropped {
                collect_dropped_after_close(generator, result);
            }
            return result;
        }
        // The generator yielded while closing: CPython treats it as closed
        // and reports the ignored GeneratorExit with the kind's wording.
        let message = match (*ptr).kind {
            FiberKind::Generator => "generator ignored GeneratorExit",
            FiberKind::Coroutine => "coroutine ignored GeneratorExit",
            FiberKind::AsyncGenerator => "async generator ignored GeneratorExit",
        };
        (*ptr).done = true;
        (*ptr).closing = false;
        (*ptr).finish_seq = next_finish_seq();
        (*ptr).release_finished_storage();
        if collect_dropped {
            collect_dropped_after_close(generator, NONE);
        }
        exc::raise_with_message(RUNTIME_ERROR, message)
    }
}

/// The `sys.set_asyncgen_hooks` callables of one thread, or `NONE`.
#[derive(Clone, Copy)]
pub(crate) struct AsyncGenHooks {
    pub(crate) firstiter: i64,
    pub(crate) finalizer: i64,
}

/// The installed hooks and the persistent root slots that keep them alive.
#[derive(Clone, Copy)]
struct InstalledHooks {
    generation: u64,
    hooks: AsyncGenHooks,
    slots: [usize; 2],
}

thread_local! {
    static ASYNCGEN_HOOKS: std::cell::Cell<Option<InstalledHooks>> =
        const { std::cell::Cell::new(None) };
}

/// The calling thread's async-generator hooks.
pub(crate) fn asyncgen_hooks() -> AsyncGenHooks {
    ASYNCGEN_HOOKS
        .with(std::cell::Cell::get)
        .filter(|installed| installed.generation == crate::heap::generation())
        .map_or(
            AsyncGenHooks {
                firstiter: NONE,
                finalizer: NONE,
            },
            |installed| installed.hooks,
        )
}

/// Installs the calling thread's hooks; `None` keeps the current one.
pub(crate) fn set_asyncgen_hooks(firstiter: Option<i64>, finalizer: Option<i64>) {
    let current = asyncgen_hooks();
    let hooks = AsyncGenHooks {
        firstiter: firstiter.unwrap_or(current.firstiter),
        finalizer: finalizer.unwrap_or(current.finalizer),
    };
    let slots = [hooks.firstiter, hooks.finalizer].map(crate::heap::add_persistent_root);
    let previous = ASYNCGEN_HOOKS.with(|cell| {
        cell.replace(Some(InstalledHooks {
            generation: crate::heap::generation(),
            hooks,
            slots,
        }))
    });
    if let Some(previous) = previous.filter(|p| p.generation == crate::heap::generation()) {
        let [firstiter, finalizer] = previous.slots;
        crate::heap::release_persistent_root(finalizer, previous.hooks.finalizer);
        crate::heap::release_persistent_root(firstiter, previous.hooks.firstiter);
    }
}

/// First use of an async generator: it takes over the `finalizer` hook and is
/// announced to `firstiter` (asyncio registers it with the running loop).
/// Returns `false` with a pending exception when the hook raised.
pub(crate) fn meet_asyncgen_hooks(agen: i64) -> bool {
    let Some(ptr) = fiber_ptr(agen) else {
        return true;
    };
    // SAFETY: `fiber_ptr` returned a live fiber payload owned by this thread.
    if unsafe { std::mem::replace(&mut (*ptr).hooked, true) } {
        return true;
    }
    let hooks = asyncgen_hooks();
    if hooks.finalizer != NONE {
        // SAFETY: as above.
        unsafe { (*ptr).finalizer = hooks.finalizer };
        crate::heap::write_barrier_edge(agen, hooks.finalizer);
    }
    if hooks.firstiter != NONE {
        let _ = crate::builtins::call(hooks.firstiter, 1, &agen);
    }
    !exc::pending()
}

/// Whether an unreachable fiber still owes its `finally` blocks a run.
///
/// The collector calls this on a candidate before finalizing it: a fiber whose
/// body started and has not finished must be closed (CPython's
/// `_PyGen_Finalize`), while a never-started or finished one has nothing to
/// run. Suspended coroutines are left to their event loop.
pub(crate) fn needs_finalization(value: i64) -> bool {
    let Some(fiber) = value::as_fiber(value) else {
        return false;
    };
    fiber.kind != FiberKind::Coroutine
        && fiber.started
        && !fiber.done
        && !fiber.running
        && !fiber.finalizer_called
}

/// Runs `close()` semantics for a generator the collector found unreachable.
///
/// The object must have been resurrected/pinned by the collector's finalizer
/// queue first (a throwing `finally` or a resurrecting body may still run
/// Python code and allocate). A pending exception left by the body is reported
/// through `report_unraisable`, exactly like CPython's `_PyGen_Finalize`.
/// Returns whether the fiber was finalized.
pub(crate) fn finalize_unreachable(value: i64) -> bool {
    if !needs_finalization(value) {
        return false;
    }
    // A collector-driven close never runs another collection: it is already
    // inside the finalizer drain (and might be running inside one).
    let _scope = CloseScope::enter();
    let finalizer = fiber_ptr(value).map_or(NONE, |ptr| {
        // SAFETY: `fiber_ptr` returned a live fiber payload owned by this
        // thread.
        unsafe {
            (*ptr).finalizer_called = (*ptr).finalizer != NONE;
            std::mem::replace(&mut (*ptr).finalizer, NONE)
        }
    });
    if finalizer == NONE {
        close_value_inner(value, false);
    } else {
        let roots = crate::heap::root_values(&[finalizer]);
        let _ = crate::builtins::call(finalizer, 1, &value);
        crate::heap::release_roots(roots);
    }
    if exc::pending() {
        let error = exc::pending_value();
        let _ = exc::clear();
        report_unraisable(error, value);
    }
    true
}

/// Builds a detached exception value and clears the pending slot.
fn detached_exception(tag: u32, message: &str) -> i64 {
    exc::raise_with_message(tag, message);
    let value = exc::pending_value();
    let _ = exc::clear();
    value
}

/// `__aiter__` of an async generator: the object is its own iterator.
pub(crate) fn async_generator_aiter(value: i64) -> i64 {
    if value::as_fiber(value)
        .map(|fiber| fiber.kind == FiberKind::AsyncGenerator)
        .unwrap_or(false)
    {
        value
    } else {
        exc::raise_with_message(TYPE_ERROR, "object is not an async iterable")
    }
}

/// What one resume of an async generator produced for a method awaitable.
///
/// CPython distinguishes the async generator's own `yield` (which the
/// `__anext__()`/`asend()`/`athrow()` awaitable reports as
/// `StopIteration(value)`) from a value yielded by an `await` inside the body
/// (which the awaitable hands back to its own driver). Hydro's eager `await`
/// records that distinction in [`FiberState::await_yield`].
pub(crate) enum AsyncGenStep {
    /// The async generator yielded one of its own items.
    Item(i64),
    /// The async generator suspended on an `await` inside its body; this is
    /// the value the awaited awaitable yielded outward.
    Awaited(i64),
    /// The async generator suspended on an asyncio wait request.
    Request,
    /// The body finished normally with this result.
    Done(i64),
    /// The resume raised; the exception was detached from the fiber.
    Failed(i64),
}

/// Resumes `agen` once on behalf of a method awaitable.
///
/// `inject` is an exception delivered at the suspension point (`NONE` for
/// none), `closing` marks an `aclose()` drive. The returned error value in
/// [`AsyncGenStep::Failed`] has already been detached from the fiber, so the
/// caller owns it and must root it while raising it.
pub(crate) fn async_gen_step(agen: i64, sent: i64, inject: i64, closing: bool) -> AsyncGenStep {
    let Some(ptr) = fiber_ptr(agen) else {
        return AsyncGenStep::Failed(detached_exception(TYPE_ERROR, "async generator expected"));
    };
    // SAFETY: `fiber_raw` returned a live fiber payload owned by this thread.
    unsafe {
        if (*ptr).done {
            return AsyncGenStep::Done((*ptr).result);
        }
        // Reject a re-entrant resume before touching the state: CPython's
        // `gen_send_ex2` leaves an executing generator completely untouched,
        // so a queued `injected`/`closing` flag must not leak into its next
        // legitimate resume.
        if reject_when_running(ptr) {
            let error = exc::pending_value();
            let _ = exc::clear();
            return AsyncGenStep::Failed(error);
        }
        // CPython's `gen_send_ex2`: a just-started generator only accepts
        // `None` (`__anext__().send(100)` reports the async-generator
        // wording and does not run the body).
        if inject == NONE && !(*ptr).started && sent != NONE {
            return AsyncGenStep::Failed(detached_exception(
                TYPE_ERROR,
                "can't send non-None value to a just-started async generator",
            ));
        }
        if inject != NONE {
            if !(*ptr).started {
                // Throwing into a just-started async generator raises the
                // exception without running the body and closes it.
                (*ptr).done = true;
                (*ptr).finish_seq = next_finish_seq();
                (*ptr).release_finished_storage();
                return AsyncGenStep::Failed(inject);
            }
            (*ptr).injected = Some(inject);
        }
        if closing {
            (*ptr).closing = true;
        }
        resume_raw(ptr, sent);
        if (*ptr).error != NONE {
            let error = std::mem::replace(&mut (*ptr).error, NONE);
            (*ptr).closing = false;
            return AsyncGenStep::Failed(error);
        }
        if exc::pending() {
            // `resume_raw` refused the resume (the generator is already
            // executing on this or an ancestor stack); report that error
            // instead of the stale yielded value.
            let error = exc::pending_value();
            let _ = exc::clear();
            return AsyncGenStep::Failed(error);
        }
        if (*ptr).done {
            (*ptr).closing = false;
            return AsyncGenStep::Done((*ptr).result);
        }
        if (*ptr).request.is_some() {
            return AsyncGenStep::Request;
        }
        if (*ptr).await_yield {
            return AsyncGenStep::Awaited((*ptr).yielded);
        }
        if (*ptr).closing {
            // A generator that catches `GeneratorExit` and yields again
            // ignores the close: CPython's `async_gen_athrow_send` reports
            // this as a `RuntimeError` and leaves the suspended generator
            // resumable.
            (*ptr).closing = false;
            return AsyncGenStep::Failed(detached_exception(
                RUNTIME_ERROR,
                "async generator ignored GeneratorExit",
            ));
        }
        AsyncGenStep::Item((*ptr).yielded)
    }
}

/// Whether an `asend()`/`athrow()` awaitable currently owns `agen`
/// (CPython's `ag_running_async`).
pub(crate) fn agen_running_async(agen: i64) -> bool {
    value::as_fiber(agen)
        .map(|fiber| fiber.running_async)
        .unwrap_or(false)
}

/// Sets [`agen_running_async`] for `agen`.
pub(crate) fn set_agen_running_async(agen: i64, running: bool) {
    if let Some(ptr) = fiber_ptr(agen) {
        // SAFETY: `fiber_raw` returned a live fiber payload.
        unsafe { (*ptr).running_async = running };
    }
}

/// Marks `agen` as closed by `aclose()` (CPython's `ag_closed`).
pub(crate) fn agen_mark_closed(agen: i64) {
    if let Some(ptr) = fiber_ptr(agen) {
        // SAFETY: `fiber_raw` returned a live fiber payload.
        unsafe { (*ptr).ag_closed = true };
    }
}

/// Whether `agen` is an async generator that has already run to completion.
pub(crate) fn agen_is_finished(agen: i64) -> bool {
    value::as_fiber(agen)
        .map(|fiber| fiber.done)
        .unwrap_or(true)
}

fn require_async_generator(agen: i64, method: &str) -> Option<*mut FiberState> {
    let Some(ptr) = fiber_ptr(agen) else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("{method}() requires an async generator"),
        );
        return None;
    };
    // SAFETY: `fiber_raw` returned a live fiber payload.
    if unsafe { (*ptr).kind } != FiberKind::AsyncGenerator {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!("{method}() requires an async generator"),
        );
        return None;
    }
    Some(ptr)
}

/// `async_generator.__anext__()`: the awaitable that advances the generator.
pub(crate) fn async_generator_anext_awaitable(agen: i64) -> i64 {
    if require_async_generator(agen, "__anext__").is_none() {
        return NONE;
    }
    crate::core::methods::asyncgen_method_awaitable(agen, "anext", NONE, NONE, false)
}

/// Synchronously advances `agen` once and returns its yielded item.
///
/// This is the internal driver behind the native `contextlib` async managers
/// and `__aenter__`/`__aexit__`: it awaits the `__anext__()` awaitable and
/// returns the item, raising `StopAsyncIteration` when the body finishes and
/// propagating the body's own exception otherwise.
pub(crate) fn async_generator_next(agen: i64) -> i64 {
    let awaitable = async_generator_anext_awaitable(agen);
    if exc::pending() {
        return NONE;
    }
    await_value(awaitable)
}

/// `async_generator.asend(value)`: the awaitable that resumes the generator
/// delivering `value`.
pub(crate) fn asend_value(agen: i64, value: i64) -> i64 {
    if require_async_generator(agen, "asend").is_none() {
        return NONE;
    }
    crate::core::methods::asyncgen_method_awaitable(agen, "asend", value, NONE, false)
}

/// `async_generator.athrow(exception)`: the awaitable that raises `exception`
/// at the suspension point.
pub(crate) fn athrow_value(agen: i64, exception: i64) -> i64 {
    if require_async_generator(agen, "athrow").is_none() {
        return NONE;
    }
    crate::core::methods::asyncgen_method_awaitable(agen, "athrow", NONE, exception, false)
}

/// `async_generator.aclose()`: the awaitable that runs the generator's
/// `finally` blocks by raising `GeneratorExit` at its suspension point.
pub(crate) fn aclose_value(agen: i64) -> i64 {
    if require_async_generator(agen, "aclose").is_none() {
        return NONE;
    }
    crate::core::methods::asyncgen_method_awaitable(agen, "aclose", NONE, NONE, true)
}

/// Queues `CancelledError` for `task`. A task that has not started is
/// finished immediately, mirroring CPython's "cancelled before first step".
pub(crate) fn cancel_value(task: i64) -> i64 {
    let Some(ptr) = fiber_ptr(task) else {
        return exc::raise_with_message(TYPE_ERROR, "cancel() requires a task");
    };
    // SAFETY: `fiber_raw` returned a live fiber payload.
    unsafe {
        if (*ptr).kind != FiberKind::Coroutine {
            return exc::raise_with_message(TYPE_ERROR, "cancel() requires a task");
        }
        if (*ptr).done || (*ptr).cancel_requested {
            return NONE;
        }
        (*ptr).cancel_requested = true;
        if !(*ptr).started {
            (*ptr).error = detached_exception(exc::CANCELLED_ERROR, "");
            (*ptr).cancelled = true;
            (*ptr).done = true;
            (*ptr).finish_seq = next_finish_seq();
            (*ptr).release_finished_storage();
            return NONE;
        }
        (*ptr).pending_raise = Some(detached_exception(exc::CANCELLED_ERROR, ""));
    }
    if current_ptr() != Some(ptr) {
        crate::modules::asyncio::wake_task(task);
    }
    NONE
}

/// Whether a task finished by propagating `CancelledError`.
pub(crate) fn is_cancelled(value: i64) -> bool {
    value::as_fiber(value)
        .map(|fiber| fiber.cancelled)
        .unwrap_or(false)
}

/// Marks a task as queued on (or removed from) the scheduler.
pub(crate) fn set_scheduled(value: i64, scheduled: bool) {
    if let Some(ptr) = fiber_ptr(value) {
        // SAFETY: `fiber_raw` returned a live fiber payload.
        unsafe { (*ptr).scheduled = scheduled };
    }
}

/// Whether a task is currently queued on the scheduler's ready/timer lists.
pub(crate) fn is_scheduled(value: i64) -> bool {
    value::as_fiber(value)
        .map(|fiber| fiber.scheduled)
        .unwrap_or(false)
}

/// Marks a coroutine as a task owned by the asyncio loop.
pub(crate) fn mark_owned(value: i64) {
    if let Some(ptr) = fiber_ptr(value) {
        // SAFETY: `fiber_raw` returned a live fiber payload.
        unsafe { (*ptr).owned = true };
    }
}

/// The exception captured by a finished task (`NONE` when it returned).
pub(crate) fn exception_value(value: i64) -> i64 {
    value::as_fiber(value)
        .map(|fiber| fiber.error)
        .unwrap_or(NONE)
}

/// One advance of a `yield from` delegate.
enum DelegateStep {
    /// The delegate produced a value for the outer generator to yield.
    Item(i64),
    /// The delegate finished normally with this result value.
    Done(i64),
    /// An exception is pending and must propagate through the outer generator.
    Failed,
}

/// Maps a pending delegate completion to [`DelegateStep::Done`]. A pending
/// `StopIteration` is the normal end of iteration and carries the delegate's
/// return value in its `value` member; every other exception propagates.
fn finish_delegate() -> DelegateStep {
    if exc::pending_tag() == STOP_ITERATION as i64 {
        let exception = exc::pending_value();
        let value = exc::exception_attr(exception, "value").unwrap_or(NONE);
        let _ = exc::clear();
        DelegateStep::Done(value)
    } else {
        DelegateStep::Failed
    }
}

/// One PEP 380 delegation method (`send`, `throw` or `close`).
enum DelegateMethod {
    /// The delegate exposes the method; it is a bound callable.
    Present(i64),
    /// The attribute does not exist (the caller decides what that means).
    Missing,
    /// The attribute lookup raised; the exception is pending.
    Failed,
}

/// Resolves `name` on a `yield from` delegate without raising for a missing
/// attribute. A lookup that raises anything other than `AttributeError` is
/// reported through [`DelegateMethod::Failed`], matching PEP 380's use of
/// `getattr(..., None)`.
fn delegate_method(delegate: i64, name: &str) -> DelegateMethod {
    let method = crate::core::methods::getattr(delegate, name.as_ptr(), name.len());
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            let _ = exc::clear();
            return DelegateMethod::Missing;
        }
        return DelegateMethod::Failed;
    }
    if method == NONE {
        DelegateMethod::Missing
    } else {
        DelegateMethod::Present(method)
    }
}

/// Calls a delegate method with one argument and maps its outcome to a
/// [`DelegateStep`]. `StopIteration` ends the delegation with its `value`.
fn call_delegate(method: i64, argument: i64) -> DelegateStep {
    let roots = crate::heap::root_values(&[method, argument]);
    let arguments = [argument];
    let item = crate::core::builtins::call(method, 1, arguments.as_ptr());
    let failed = exc::pending();
    crate::heap::release_roots(roots);
    if failed {
        finish_delegate()
    } else {
        DelegateStep::Item(item)
    }
}

/// Calls a no-argument delegate method (`close`). Returns whether an
/// exception is pending; the caller propagates it.
fn call_delegate_no_args(method: i64) -> bool {
    let roots = crate::heap::root_values(&[method]);
    let _ = crate::core::builtins::call(method, 0, std::ptr::null());
    let failed = exc::pending();
    crate::heap::release_roots(roots);
    failed
}

/// One checked send step directly on a generator fiber payload.
///
/// This is the hot path shared by `await` of `@types.coroutine` generators and
/// delegated generators: it records the fiber's handle, validates the state,
/// resumes without allocating a `StopIteration`, and classifies the outcome
/// straight from the fiber fields (no intermediate `CoroutineStep` dispatch or
/// duplicate payload lookups). A pending exception is handed to
/// [`finish_delegate`], which maps `StopIteration(value)` to normal completion.
///
/// # Safety
///
/// `ptr` must point at a live generator fiber owned by the calling thread and
/// `delegate` must be its tagged handle.
#[inline]
unsafe fn advance_generator_step(ptr: *mut FiberState, delegate: i64, sent: i64) -> DelegateStep {
    note_self_handle(ptr, delegate);
    // SAFETY: caller contract.
    unsafe {
        if (*ptr).running {
            reject_when_running(ptr);
            return DelegateStep::Failed;
        }
        if (*ptr).done {
            if (*ptr).kind == FiberKind::Coroutine {
                exc::raise_with_message(RUNTIME_ERROR, "cannot reuse already awaited coroutine");
            } else {
                exc::raise_with_message(STOP_ITERATION, "");
            }
            return finish_delegate();
        }
        if !(*ptr).started && sent != NONE {
            let message = if (*ptr).kind == FiberKind::Coroutine {
                "can't send non-None value to a just-started coroutine"
            } else {
                "can't send non-None value to a just-started generator"
            };
            exc::raise_with_message(TYPE_ERROR, message);
            return DelegateStep::Failed;
        }
        resume_raw(ptr, sent);
        if (*ptr).error != NONE {
            raise_fiber_error(ptr);
            return finish_delegate();
        }
        if (*ptr).done {
            return DelegateStep::Done((*ptr).result);
        }
        DelegateStep::Item((*ptr).yielded)
    }
}

/// Advances a `yield from` delegate by one step, forwarding `sent`.
///
/// A delegated generator uses the same `send` semantics as a Python call
/// (including `StopIteration` on completion and exception propagation). Any
/// other delegate follows PEP 380: `next()` while the sent value is `None`,
/// otherwise its `send` method. Only a genuinely absent `send` raises
/// `AttributeError`.
fn advance_delegate(delegate: i64, is_generator: bool, sent: i64) -> DelegateStep {
    if is_generator {
        // The checked step avoids allocating a StopIteration exception for
        // the common `@types.coroutine` completion; every error still lands
        // in the pending slot and is classified by `finish_delegate`. This is
        // a plain `send`, so even an exception-looking `sent` value stays a
        // value (never a `throw`).
        let Some(ptr) = fiber_ptr(delegate) else {
            exc::raise_with_message(TYPE_ERROR, "send() requires a generator object");
            return DelegateStep::Failed;
        };
        // SAFETY: `fiber_ptr` returned a live generator payload.
        return unsafe { advance_generator_step(ptr, delegate, sent) };
    }
    if sent != NONE {
        return match delegate_method(delegate, "send") {
            DelegateMethod::Present(method) => call_delegate(method, sent),
            DelegateMethod::Missing => {
                exc::raise_with_message(
                    ATTRIBUTE_ERROR,
                    &format!(
                        "'{}' object has no attribute 'send'",
                        value::type_name(delegate)
                    ),
                );
                DelegateStep::Failed
            }
            DelegateMethod::Failed => DelegateStep::Failed,
        };
    }
    // A user iterator's `StopIteration(value)` carries the delegation result.
    // `iter::iter_next` deliberately clears that exception for ordinary
    // iteration, so drive an instance `__next__` here and keep its payload.
    if let Some(instance) = value::as_instance(delegate) {
        if let Some(value::ClassEntry::Method(_, function)) =
            value::class_lookup(instance.class, "__next__")
        {
            let arguments = [delegate];
            let item = crate::core::builtins::call(function, 1, arguments.as_ptr());
            if exc::pending() {
                return finish_delegate();
            }
            return DelegateStep::Item(item);
        }
    }
    let mut out = NONE;
    if crate::iter::iter_next(delegate, &mut out) == 1 {
        DelegateStep::Item(out)
    } else if exc::pending() {
        finish_delegate()
    } else {
        DelegateStep::Done(NONE)
    }
}

/// Forwards an injected exception into a `yield from` delegate.
///
/// A generator receives `throw()`; any other object uses its own `throw`
/// method when it has one, and otherwise the exception propagates unchanged
/// through the outer generator (PEP 380's bare `raise`).
fn throw_delegate(delegate: i64, is_generator: bool, exception: i64) -> DelegateStep {
    if is_generator {
        return match resume_throw_step(delegate, exception) {
            CoroutineStep::Yielded(item) => DelegateStep::Item(item),
            CoroutineStep::Finished(value) => {
                // `throw_value` consumes a finishing delegate's result so a
                // later resume reports the bare StopIteration; preserve that
                // observable state on the internal checked path as well.
                if let Some(ptr) = fiber_ptr(delegate) {
                    // SAFETY: `fiber_raw` returned a live fiber payload.
                    let _ = unsafe { std::mem::replace(&mut (*ptr).result, NONE) };
                }
                DelegateStep::Done(value)
            }
            CoroutineStep::Raised => finish_delegate(),
        };
    }
    match delegate_method(delegate, "throw") {
        DelegateMethod::Present(method) => call_delegate(method, exception),
        DelegateMethod::Missing => {
            exc::raise_value_unchained(exception);
            DelegateStep::Failed
        }
        DelegateMethod::Failed => DelegateStep::Failed,
    }
}

/// Reports the pending exception through `sys.unraisablehook`, clearing the
/// pending slot (CPython's `PyErr_FormatUnraisable`).
///
/// `yield from` uses this for a non-generator delegate whose `close`
/// attribute lookup raised: CPython's `gen_close_iter` reports that error as
/// unraisable and lets the close finish normally instead of propagating it.
fn report_unraisable(exception: i64, object: i64) {
    note_unraisable_report();
    let _ = exc::clear();
    let hook = crate::modules::module_get_by_name("sys", "unraisablehook");
    if hook == NONE {
        return;
    }
    // A namespace is one of the two shapes `sys.unraisablehook` accepts and
    // supports attribute access, so `unraisable.exc_type` works for hooks
    // that capture the argument (CPython's `UnraisableHookArgs`).
    let unraisable = value::namespace_new(vec![
        ("exc_type".to_string(), value::type_class(exception)),
        ("exc_value".to_string(), exception),
        ("exc_traceback".to_string(), NONE),
        ("err_msg".to_string(), NONE),
        ("object".to_string(), object),
    ]);
    let roots = crate::heap::root_values(&[hook, unraisable]);
    let arguments = [unraisable];
    let _ = crate::core::builtins::call(hook, 1, arguments.as_ptr());
    // A raising hook is itself unraisable; it must not become the outcome of
    // the generator's close.
    if exc::pending() {
        let _ = exc::clear();
    }
    crate::heap::release_roots(roots);
}

/// `yield from iterable`: drives `iterable` from the running generator.
///
/// Each delegated item is yielded through the outer generator. `send` values
/// are forwarded to a delegated generator; `throw` exceptions are forwarded
/// as well, and `close` closes the delegate first so its `finally` blocks run.
/// The expression evaluates to the delegate's return value (`None` for a plain
/// iterator). Outside a running generator this raises `RuntimeError`.
pub(crate) fn yield_from_value(iterable: i64) -> i64 {
    let Some(outer) = current_ptr() else {
        return exc::raise_with_message(RUNTIME_ERROR, "'yield from' outside of a generator");
    };
    // SAFETY: `outer` is the running fiber installed by `resume_raw`.
    if unsafe { (*outer).kind } != FiberKind::Generator {
        return exc::raise_with_message(RUNTIME_ERROR, "'yield from' outside of a generator");
    }
    let delegate = crate::iter::iter_of(iterable);
    if exc::pending() {
        return NONE;
    }
    delegate_iterator(outer, delegate, false)
}

/// Tight `yield from` loop for a plain generator delegating to a plain
/// generator: the delegate payload is looked up once and each item steps it
/// directly with [`advance_generator_step`] and suspends the outer generator
/// with [`yield_generator_ptr`], without re-dispatching through the generic
/// delegate helpers.
///
/// # Safety
///
/// `outer` must be the running generator fiber, and `delegate_ptr` must be
/// the live plain-generator payload of `delegate`.
#[inline]
unsafe fn delegate_generator_loop(
    outer: *mut FiberState,
    delegate: i64,
    delegate_ptr: *mut FiberState,
) -> i64 {
    // SAFETY: caller contract.
    unsafe {
        let mut to_send = NONE;
        let mut pending_item: Option<i64> = None;
        loop {
            let item = match pending_item.take() {
                Some(item) => item,
                None => match advance_generator_step(delegate_ptr, delegate, to_send) {
                    DelegateStep::Item(item) => item,
                    DelegateStep::Done(value) => {
                        // The frame has left the `SEND` opcode; CPython's
                        // `gi_yieldfrom` returns to `None`.
                        (*outer).yieldfrom = NONE;
                        return value;
                    }
                    DelegateStep::Failed => {
                        (*outer).yieldfrom = NONE;
                        return NONE;
                    }
                },
            };
            let sent = yield_generator_ptr(outer, item);
            if sent != YIELD_ERROR {
                to_send = sent;
                continue;
            }
            // Take the injected exception before `close_value`/`throw_value`
            // can overwrite the pending slot; the native local keeps it
            // rooted.
            let exception = exc::pending_value();
            let tag = exc::pending_tag();
            let _ = exc::clear();
            if tag == exc::GENERATOR_EXIT as i64 {
                // `close()`: close the delegate first so its `finally` blocks
                // run, then re-raise GeneratorExit through the outer
                // generator.
                close_value(delegate);
                if exc::pending() {
                    (*outer).yieldfrom = NONE;
                    return NONE;
                }
                (*outer).yieldfrom = NONE;
                exc::raise_value_unchained(exception);
                return NONE;
            }
            // `throw()`: forward the exception; a value yielded by the
            // delegate's handler is yielded again by the outer generator.
            pending_item = match throw_delegate(delegate, true, exception) {
                DelegateStep::Item(item) => Some(item),
                DelegateStep::Done(value) => {
                    (*outer).yieldfrom = NONE;
                    return value;
                }
                DelegateStep::Failed => {
                    (*outer).yieldfrom = NONE;
                    return NONE;
                }
            };
        }
    }
}

/// Drives an iterator as a `yield from`/`await` delegate.
///
/// The send/throw/close forwarding is PEP 380's. `allow_coroutine` is set by
/// the await path: a coroutine fiber has no own `yield`, so delegate items
/// suspend through [`await_yield`] (recorded as an `await` yield) instead of
/// [`yield_value`]. [`yield_from_value`] rejects non-generator fibers before
/// reaching this function.
fn delegate_iterator(outer: *mut FiberState, delegate: i64, allow_coroutine: bool) -> i64 {
    // SAFETY: `outer` is the running fiber installed by `resume_raw`.
    let outer_is_generator = unsafe { (*outer).kind } == FiberKind::Generator;
    debug_assert!(outer_is_generator || allow_coroutine);
    let delegate_ptr = fiber_ptr(delegate);
    let delegate_is_generator = delegate_ptr
        .map(|ptr| unsafe { (*ptr).kind == FiberKind::Generator })
        .unwrap_or(false);
    // Delegating to a generator that is still on a stack (the outer one or an
    // ancestor in a cycle) would resume a running fiber.
    if delegate_ptr.is_some_and(|ptr| unsafe { (*ptr).running }) {
        return exc::raise_with_message(VALUE_ERROR, "generator already executing");
    }
    // `gi_yieldfrom` names the active delegate while the outer generator is
    // suspended (or running) inside this expression. The field is also the
    // delegate's only GC edge for a plain iterator built by `iter_of`, so it
    // is installed before the first allocation or suspension. An `await`
    // delegation (coroutine or async generator) has no `gi_yieldfrom`.
    if outer_is_generator {
        unsafe { (*outer).yieldfrom = delegate };
    }
    let generator_delegate = if outer_is_generator && delegate_is_generator {
        delegate_ptr
    } else {
        None
    };
    if let Some(delegate_ptr) = generator_delegate {
        return unsafe { delegate_generator_loop(outer, delegate, delegate_ptr) };
    }

    let mut to_send = NONE;
    let mut pending_item: Option<i64> = None;
    loop {
        let item = match pending_item.take() {
            Some(item) => item,
            None => {
                let step = if delegate_is_generator {
                    if let Some(delegate_ptr) = delegate_ptr {
                        unsafe { advance_generator_step(delegate_ptr, delegate, to_send) }
                    } else {
                        advance_delegate(delegate, true, to_send)
                    }
                } else {
                    advance_delegate(delegate, false, to_send)
                };
                match step {
                    DelegateStep::Item(item) => item,
                    DelegateStep::Done(value) => {
                        // The frame has left the `SEND` opcode; CPython's
                        // `gi_yieldfrom` returns to `None`.
                        unsafe { (*outer).yieldfrom = NONE };
                        return value;
                    }
                    DelegateStep::Failed => {
                        unsafe { (*outer).yieldfrom = NONE };
                        return NONE;
                    }
                }
            }
        };
        // Suspend the outer generator with the delegate's item. The result is
        // the next `send` value; a pending exception means `throw`/`close`
        // interrupted the delegation. A coroutine's suspension is an `await`
        // yield, which `await_yield` records for the async-generator
        // awaitables and for `throw()`/`close()` injection.
        let (sent, failed) = if !outer_is_generator {
            let sent = await_yield(item).unwrap_or(NONE);
            (sent, exc::pending())
        } else {
            let sent = unsafe { yield_generator_ptr(outer, item) };
            if sent == YIELD_ERROR {
                (NONE, true)
            } else {
                (sent, false)
            }
        };
        if !failed {
            to_send = sent;
            continue;
        }
        // Take the injected exception before `close_value`/`throw_value` can
        // overwrite the pending slot; the native local keeps it rooted.
        let exception = exc::pending_value();
        let tag = exc::pending_tag();
        let _ = exc::clear();
        if tag == exc::GENERATOR_EXIT as i64 {
            // `close()`: close the delegate first so its `finally` blocks
            // run, then re-raise GeneratorExit through the outer generator.
            if delegate_is_generator {
                close_value(delegate);
                if exc::pending() {
                    unsafe { (*outer).yieldfrom = NONE };
                    return NONE;
                }
            } else {
                // PEP 380 also closes a non-generator delegate that exposes
                // `close`; a missing method just skips this step.
                match delegate_method(delegate, "close") {
                    DelegateMethod::Present(method) => {
                        if call_delegate_no_args(method) {
                            unsafe { (*outer).yieldfrom = NONE };
                            return NONE;
                        }
                    }
                    DelegateMethod::Missing => {}
                    DelegateMethod::Failed => {
                        // Only a missing `close` is skipped. A lookup that
                        // raised other than `AttributeError` is reported as
                        // unraisable and the close continues, exactly like
                        // CPython's `gen_close_iter`.
                        report_unraisable(exc::pending_value(), delegate);
                    }
                }
            }
            unsafe { (*outer).yieldfrom = NONE };
            exc::raise_value_unchained(exception);
            return NONE;
        }
        // `throw()`: forward the exception; a value yielded by the delegate's
        // handler is yielded again by the outer generator.
        pending_item = match throw_delegate(delegate, delegate_is_generator, exception) {
            DelegateStep::Item(item) => Some(item),
            DelegateStep::Done(value) => {
                unsafe { (*outer).yieldfrom = NONE };
                return value;
            }
            DelegateStep::Failed => {
                unsafe { (*outer).yieldfrom = NONE };
                return NONE;
            }
        };
    }
}

/// Resume a fiber by tagged value; `None` if `value` is not a fiber.
pub(crate) fn resume_value(value: i64) -> Option<bool> {
    let ptr = fiber_ptr(value)?;
    note_self_handle(ptr, value);
    // Iteration and `await` deliver `None`; only `send()` passes a value.
    // SAFETY: `fiber_raw` returned the address of a live fiber payload.
    Some(unsafe { resume_raw(ptr, NONE) })
}

/// Takes the outstanding suspension request (if any).
pub(crate) fn take_request(value: i64) -> Option<WaitRequest> {
    let ptr = fiber_ptr(value)?;
    // SAFETY: `fiber_raw` returned the address of a live fiber payload.
    unsafe { (*ptr).request.take() }
}

/// Waits for a task the scheduler owns without resuming it here.
fn await_scheduled_task(value: i64, ptr: *mut FiberState) -> i64 {
    if unsafe { (*ptr).done } {
        return finish_value(value);
    }
    if current_ptr().is_none() {
        crate::modules::asyncio::drive_join_tasks(&[value]);
        let token = crate::heap::root_values(&[value]);
        let result = finish_value(value);
        crate::heap::release_roots(token);
        return result;
    }
    loop {
        if unsafe { (*ptr).done } {
            return finish_value(value);
        }
        let _ = suspend_current(Some(WaitRequest::Join(vec![value])));
        if exc::pending() {
            return NONE;
        }
    }
}

/// Awaits a generator-based coroutine (`@types.coroutine`) by delegating to
/// it.
///
/// The delegate's items are yielded outward through the awaiting fiber by
/// [`await_yield`]; values sent back are forwarded to the generator, and an
/// exception delivered to the awaiting fiber is forwarded with `throw()`
/// (or `close()` for `GeneratorExit`), exactly like PEP 380 delegation. The
/// await expression evaluates to the generator's return value.
fn await_generator(delegate: i64, ptr: *mut FiberState) -> i64 {
    // SAFETY: `ptr` is the live generator payload of `delegate`.
    let mut item = match unsafe { advance_generator_step(ptr, delegate, NONE) } {
        DelegateStep::Item(item) => item,
        DelegateStep::Done(value) => return value,
        DelegateStep::Failed => return NONE,
    };
    loop {
        let sent = match await_yield(item) {
            Some(sent) => sent,
            // No enclosing fiber: nothing can consume the yield, so resume
            // the delegate eagerly (`await` at the native top level).
            None => NONE,
        };
        if !exc::pending() {
            // SAFETY: `ptr` is the live generator payload of `delegate`.
            item = match unsafe { advance_generator_step(ptr, delegate, sent) } {
                DelegateStep::Item(item) => item,
                DelegateStep::Done(value) => return value,
                DelegateStep::Failed => return NONE,
            };
            continue;
        }
        let exception = exc::pending_value();
        let tag = exc::pending_tag();
        let _ = exc::clear();
        if tag == exc::GENERATOR_EXIT as i64 {
            // Closing the awaiter closes the delegate first, then re-raises
            // `GeneratorExit` so the awaiting body's handlers run.
            close_value(delegate);
            if exc::pending() {
                return NONE;
            }
            raise_detached(exception);
            return NONE;
        }
        item = match throw_delegate(delegate, true, exception) {
            DelegateStep::Item(item) => item,
            DelegateStep::Done(value) => return value,
            DelegateStep::Failed => return NONE,
        };
    }
}

/// Whether `value` is an iterator (`tp_iternext != NULL`): a native runtime
/// iterator, a generator fiber, or an instance whose class defines
/// `__next__`. CPython's `_PyCoro_GetAwaitableIter` applies the same check to
/// the result of `__await__()`; an iterable that is not its own iterator
/// (list, str, ...) is rejected.
fn is_iterator(value: i64) -> bool {
    value::as_iter(value).is_some()
        || value::as_fiber(value)
            .map(|fiber| fiber.kind == FiberKind::Generator)
            .unwrap_or(false)
        || value::as_instance(value)
            .map(|instance| value::class_lookup(instance.class, "__next__").is_some())
            .unwrap_or(false)
}

/// Drives an awaitable iterator outside any fiber (top-level `await`).
///
/// No driver can consume the delegate's yielded items, so they are discarded
/// and the delegate is resumed with `None`, matching the eager top-level await
/// model.
fn drive_delegate_eagerly(delegate: i64) -> i64 {
    let delegate_is_generator = value::as_fiber(delegate)
        .map(|fiber| fiber.kind == FiberKind::Generator)
        .unwrap_or(false);
    if value::as_fiber(delegate)
        .map(|fiber| fiber.running)
        .unwrap_or(false)
    {
        return exc::raise_with_message(VALUE_ERROR, "generator already executing");
    }
    let mut to_send = NONE;
    loop {
        match advance_delegate(delegate, delegate_is_generator, to_send) {
            DelegateStep::Item(_) => to_send = NONE,
            DelegateStep::Done(value) => return value,
            DelegateStep::Failed => return NONE,
        }
    }
}

/// Awaits an object whose class defines `__await__`.
///
/// CPython's `_PyCoro_GetAwaitableIter` calls the bound `__await__`, rejects a
/// result that is not an iterator with its dedicated `TypeError`, and then
/// drives that iterator exactly like `yield from` (inside a coroutine, each
/// item is an `await` yield). Returns `None` when `value` is not an
/// `__await__`-implementing instance, so [`await_value`] keeps the eager
/// behaviour for plain values.
fn await_awaitable(value: i64) -> Option<i64> {
    let class = value::instance_class_value(value)?;
    value::class_lookup(class, "__await__")?;
    let roots = crate::heap::root_values(std::slice::from_ref(&value));
    let method = crate::core::methods::getattr(value, b"__await__".as_ptr(), "__await__".len());
    if exc::pending() {
        crate::heap::release_roots(roots);
        return Some(NONE);
    }
    let method_roots = crate::heap::root_values(std::slice::from_ref(&method));
    let result = crate::core::builtins::call(method, 0, std::ptr::null());
    let failed = exc::pending();
    crate::heap::release_roots(method_roots);
    crate::heap::release_roots(roots);
    if failed {
        return Some(NONE);
    }
    // CPython distinguishes the "returned a coroutine" shape (the iterator
    // protocol must not be satisfied by another coroutine) from every other
    // non-iterator result.
    if value::as_fiber(result).is_some_and(|fiber| fiber.kind == FiberKind::Coroutine) {
        return Some(exc::raise_with_message(
            TYPE_ERROR,
            "__await__() returned a coroutine",
        ));
    }
    if !is_iterator(result) {
        return Some(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "__await__() returned non-iterator of type '{}'",
                value::type_name(result)
            ),
        ));
    }
    // The delegate is the iterator's only native edge while the loop holds it
    // across allocations and suspensions.
    let roots = crate::heap::root_values(std::slice::from_ref(&result));
    let outcome = match current_ptr() {
        Some(outer) => delegate_iterator(outer, result, true),
        None => drive_delegate_eagerly(result),
    };
    crate::heap::release_roots(roots);
    Some(outcome)
}

/// Awaits an exact `_asyncio.Future`/`_asyncio.Task` without materialising a
/// `FutureIter`, bound `__next__`/`send` method calls, or `StopIteration`.
///
/// Mirrors `FutureIter.step` in `modules/asyncio/future.rs`: a pending future
/// sets `_asyncio_future_blocking` and yields itself to the driving Task (or
/// the enclosing coroutine driver), ignoring every value sent back in; a
/// finished future publishes its result or exception through
/// `future_get_result_internal`. An exception thrown into the await point is
/// propagated with the same chaining `FutureIter.throw` / `delegate_iterator`
/// apply.
fn await_exact_future(value: i64) -> i64 {
    let roots = crate::heap::root_values(&[value]);
    let outcome = await_exact_future_inner(value);
    crate::heap::release_roots(roots);
    outcome
}

fn await_exact_future_inner(value: i64) -> i64 {
    use crate::modules::asyncio::future;
    loop {
        let state = future::future_state(value);
        if state == future::FUTURE_PENDING {
            // `future_state` only reports pending for a live future (it
            // returns -1 when the loop is absent), so reading/setting the
            // blocking marker is a plain field access. This
            // avoids the extra loop lookup, root scope and liveness re-check
            // of `future_blocking_get`/`future_blocking_set`.
            if future::future_is_blocking(value) {
                // `FutureIter` refuses to yield the same future twice: the
                // Task must have cleared the blocking marker when it registered
                // the done callback.
                return exc::raise_with_message(RUNTIME_ERROR, "await wasn't used with future");
            }
            future::future_mark_blocking(value);
            // The suspension point: `await_yield` stores the future as the
            // awaitable's yielded item and returns the value sent back in
            // (ignored by `FutureIter`) or raises an injected exception.
            let _ = await_yield(value);
            if exc::pending() {
                let error = exc::pending_value();
                let tag = exc::pending_tag();
                let _ = exc::clear();
                if tag == exc::GENERATOR_EXIT as i64 {
                    // `FutureIter.close` just clears its reference; the
                    // GeneratorExit is re-raised unchanged.
                    exc::raise_value_unchained(error);
                    return NONE;
                }
                // `FutureIter.throw` publishes the exception through a
                // source-level raise (recording the site/traceback and
                // implicit context exactly like the generic delegate).
                exc::raise_value(error);
                if exc::pending_tag() == STOP_ITERATION as i64 {
                    // The generic delegate classifies a `StopIteration`
                    // thrown into the await point as normal completion
                    // carrying its `.value` (`finish_delegate`).
                    let exception = exc::pending_value();
                    let value = exc::exception_attr(exception, "value").unwrap_or(NONE);
                    let _ = exc::clear();
                    return value;
                }
                return NONE;
            }
            continue;
        }
        return future::future_get_result_internal(value);
    }
}

/// `hydro_await`: drives an awaitable value.
///
/// An unawaited async-generator method object is consumed by the await and
/// completes with `None`; a non-fiber value that implements `__await__` is
/// delegated to its iterator; every other non-fiber value raises CPython's
/// `TypeError` (`'int' object can't be awaited`). The one exception is the
/// `None` an eager native helper returns right after it suspended and resumed
/// this fiber itself (`asyncio.sleep`, a task join): its await already ran, so
/// the following `await` of that `None` is that completion.
///
/// A coroutine/generator fiber is resumed until it finishes. A suspension with
/// a wait request either suspends the calling fiber with the same request
/// (nested `await`) or is serviced synchronously at the top level.
pub(crate) fn await_value(value: i64) -> i64 {
    let eager_resume = take_eager_resume();
    let Some(ptr) = fiber_ptr(value) else {
        // Exact asyncio futures/tasks are awaited directly. Subclasses keep
        // the generic `__await__` path (they may override the protocol), and
        // the top-level eager model has no enclosing suspension point to yield
        // the future to, so it uses the generic delegate walk unchanged.
        if value::as_instance(value).is_some() && current_ptr().is_some() && !hooks_active_fast() {
            let is_exact = crate::modules::asyncio::future::is_exact_future(value)
                || crate::modules::asyncio::task::is_exact_task(value);
            if is_exact {
                return await_exact_future(value);
            }
            if crate::modules::asyncio::stream_await::is_stream_wait_awaitable(value) {
                return crate::modules::asyncio::stream_await::await_stream_wait(value);
            }
            if crate::modules::asyncio::stream_await::is_read_exactly_awaitable(value) {
                return crate::modules::asyncio::stream_await::await_read_exactly(value);
            }
            if crate::modules::asyncio::stream_await::is_immediate_awaitable(value) {
                return crate::modules::asyncio::stream_await::await_immediate(value);
            }
        }
        if let Some(result) = crate::core::methods::await_asyncgen_method(value) {
            return result;
        }
        if let Some(result) = await_awaitable(value) {
            return result;
        }
        if value == NONE && eager_resume {
            return NONE;
        }
        // CPython requires an awaitable: a coroutine, a generator-based
        // coroutine, or an object implementing `__await__`. Any other value
        // (including `None` and numbers) raises instead of passing through.
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object can't be awaited", value::type_name(value)),
        );
    };
    if current_ptr() == Some(ptr) {
        return exc::raise_with_message(RUNTIME_ERROR, "cannot await the running coroutine");
    }
    // Coroutines are awaitable directly; a generator-based coroutine
    // (`@types.coroutine`) is awaited by delegating to it exactly like
    // `yield from` (its yields are propagated to our own driver). An async
    // generator is only driven through its `__anext__()`/`asend()` awaitables.
    match unsafe { (*ptr).kind } {
        FiberKind::Coroutine => {}
        FiberKind::Generator => {
            // CPython's `GET_AWAITABLE` accepts a generator only when its
            // code carries `CO_ITERABLE_COROUTINE` (`@types.coroutine`); a
            // plain generator is an iterator, not an awaitable. This is what
            // makes `await` of an `__anext__()` that returned a generator a
            // `TypeError`.
            if !unsafe { (*ptr).iterable_coroutine } {
                return exc::raise_with_message(TYPE_ERROR, "'generator' object can't be awaited");
            }
            let Some(_depth) = AwaitDepthGuard::enter() else {
                return exc::raise_with_message(
                    RECURSION_ERROR,
                    "maximum recursion depth exceeded",
                );
            };
            return await_generator(value, ptr);
        }
        FiberKind::AsyncGenerator => {
            return exc::raise_with_message(TYPE_ERROR, "'async_generator' object is not awaitable")
        }
    }
    // A coroutine already executing on an ancestor (or its own) stack is
    // being awaited from inside itself; CPython rejects that with its
    // dedicated wording instead of "already executing".
    if unsafe { (*ptr).running } {
        return exc::raise_with_message(RUNTIME_ERROR, "coroutine is being awaited already");
    }
    // A task owned by the driver must not be resumed from the awaiting
    // fiber's stack: the scheduler will run it. Wait through a join request
    // instead, so `await task` observes the task's completion without
    // executing it twice.
    if unsafe { (*ptr).owned } {
        return await_scheduled_task(value, ptr);
    }
    if unsafe { (*ptr).done } {
        return exc::raise_with_message(RUNTIME_ERROR, "cannot reuse already awaited coroutine");
    }
    note_self_handle(ptr, value);
    let Some(_depth) = AwaitDepthGuard::enter() else {
        return exc::raise_with_message(RECURSION_ERROR, "maximum recursion depth exceeded");
    };
    // SAFETY: `fiber_raw` returned a live fiber payload. The awaited value
    // stays reachable through the awaiting fiber's field while it runs.
    let caller = current_ptr();
    if let Some(caller) = caller {
        unsafe { (*caller).awaiting = value };
    }
    let clear_awaiting = |ptr: *mut FiberState| {
        // SAFETY: `ptr` is the live calling fiber installed by `resume_raw`.
        unsafe { (*ptr).awaiting = NONE };
    };
    // Value delivered to the awaited coroutine's next resume. A propagated
    // `await` yield forwards the value the outer driver sends back in (or an
    // exception thrown into the outer fiber's suspension point).
    let mut send_to_inner = NONE;
    loop {
        if unsafe { (*ptr).done } {
            if let Some(caller) = caller {
                clear_awaiting(caller);
            }
            return finish_value(value);
        }
        // SAFETY: `ptr` is live and not done.
        unsafe { resume_raw(ptr, send_to_inner) };
        send_to_inner = NONE;
        if unsafe { (*ptr).done } {
            if let Some(caller) = caller {
                clear_awaiting(caller);
            }
            return finish_value(value);
        }
        if unsafe { (*ptr).await_yield } {
            // The awaited coroutine delegated to an `await`able that yielded
            // an item (CPython's `yield from` chain, e.g. a Future's
            // `__await__` yielding itself to the Task). Propagate the item
            // outward through the caller's await point, then deliver the
            // value sent back in to the inner coroutine.
            let yielded = unsafe { (*ptr).yielded };
            let sent = await_yield(yielded).unwrap_or(NONE);
            if exc::pending() {
                let error = exc::pending_value();
                let tag = exc::pending_tag();
                let _ = exc::clear();
                if tag == exc::GENERATOR_EXIT as i64 {
                    unsafe { (*ptr).closing = true };
                }
                unsafe { (*ptr).injected = Some(error) };
                send_to_inner = NONE;
            } else {
                send_to_inner = sent;
            }
            continue;
        }
        let has_request = unsafe { (*ptr).request.is_some() };
        if !has_request {
            // A bare coroutine suspension: resume it again, delivering
            // `None`, mirroring a bare `yield` inside a coroutine.
            continue;
        }
        if current_ptr().is_none() {
            service_pending_request(ptr);
        } else {
            // Propagate the request outwards: the caller's driver decides how
            // to service it. `suspend_current` delivers a cancellation queued
            // for this fiber.
            let request = unsafe { (*ptr).request.take() };
            let _ = suspend_current(request);
            if exc::pending() {
                let error = exc::pending_value();
                let tag = exc::pending_tag();
                let _ = exc::clear();
                if tag == exc::GENERATOR_EXIT as i64 {
                    unsafe { (*ptr).closing = true };
                }
                unsafe { (*ptr).injected = Some(error) };
                send_to_inner = NONE;
                continue;
            }
        }
    }
}

// -------------------------------------------------------------------------
// `await f(...)` without a coroutine object
// -------------------------------------------------------------------------

/// Native stack that must be left to run an awaited body on the current stack.
/// Below it the call gets its own fiber, so a deep `await` chain continues on
/// fresh stacks and is bounded by [`MAX_AWAIT_DEPTH`] alone.
const INLINE_AWAIT_ROOM: usize = 512 * 1024;

/// Bound arguments an [`InlineCall`] can carry; longer calls create a fiber.
const INLINE_AWAIT_ARGS: usize = 12;

/// An `async def` call whose arguments are bound and whose body has not run.
#[derive(Clone, Copy)]
struct InlineCall {
    entry: usize,
    argc: usize,
    args: [i64; INLINE_AWAIT_ARGS],
}

impl InlineCall {
    fn new(entry: usize, args: impl ExactSizeIterator<Item = i64>) -> Option<InlineCall> {
        let argc = args.len();
        if entry == 0 || argc > INLINE_AWAIT_ARGS {
            return None;
        }
        let mut call = InlineCall {
            entry,
            argc,
            args: [NONE; INLINE_AWAIT_ARGS],
        };
        for (slot, arg) in call.args.iter_mut().zip(args) {
            *slot = arg;
        }
        Some(call)
    }
}

thread_local! {
    /// Set while the binder prepares the arguments of a directly awaited call:
    /// it hands them over through [`INLINE_CALL`] instead of creating a fiber.
    /// No Python code runs while this is set.
    static INLINE_REQUESTED: Cell<bool> = const { Cell::new(false) };
    static INLINE_CALL: Cell<Option<InlineCall>> = const { Cell::new(None) };
}

/// Called where a coroutine object would be created. Returns whether the call
/// was taken over by a directly awaiting caller, which then runs the body.
#[inline]
pub(crate) fn hand_over_inline_call(entry: usize, args: &[i64]) -> bool {
    if !INLINE_REQUESTED.with(|flag| flag.replace(false)) {
        return false;
    }
    let call = InlineCall::new(entry, args.iter().copied());
    INLINE_CALL.with(|slot| slot.set(call));
    call.is_some()
}

/// Whether an awaited body may run on the current stack.
///
/// The awaiting body must itself be a coroutine or an async generator, so a
/// suspension inside the callee suspends it like CPython's `await` chain does.
/// Trace hooks and origin tracking observe coroutine objects and keep them.
#[inline]
fn can_await_inline() -> bool {
    // SAFETY: `current_ptr` is the live fiber running on this thread.
    current_ptr().is_some_and(|ptr| unsafe { (*ptr).kind } != FiberKind::Generator)
        && !hooks_active_fast()
        && !crate::core::trace::tracks_coroutine_origin()
        && stack_has_room(INLINE_AWAIT_ROOM)
}

/// Runs an `async def` body on the current stack and returns its result.
///
/// The body needs no scheduling of its own: every suspension point acts on the
/// running fiber, so the awaiting coroutine and this body suspend together.
fn run_inline(call: &InlineCall) -> i64 {
    let _ = take_eager_resume();
    let Some(_depth) = AwaitDepthGuard::enter() else {
        return exc::raise_with_message(RECURSION_ERROR, "maximum recursion depth exceeded");
    };
    let args = &call.args[..call.argc];
    let roots = crate::heap::root_values(args);
    // SAFETY: `entry` is the generated wrapper of an `async def` function, which
    // has exactly this signature and reads `argc` bound arguments.
    let body: extern "C" fn(*const i64) -> i64 = unsafe { std::mem::transmute(call.entry) };
    let result = body(args.as_ptr());
    crate::heap::release_roots(roots);
    if !exc::pending() {
        return result;
    }
    if exc::pending_tag() == STOP_ITERATION as i64 {
        // PEP 479, as in `fiber_trampoline`.
        if let Some(message) = pep479_message(FiberKind::Coroutine, STOP_ITERATION) {
            exc::raise_generator_stop(exc::pending_value(), message);
        }
    }
    NONE
}

/// `await function(receiver, *args)` for a plain `async def` function, without
/// creating the coroutine object nobody else could see. `None` means that the
/// call has to go through a coroutine object; nothing ran in that case.
pub(crate) fn await_function(function: i64, receiver: Option<i64>, args: &[i64]) -> Option<i64> {
    let func = value::as_function(function)?;
    if func.flags & (value::FUNCTION_FLAG_ASYNC | value::FUNCTION_FLAG_GENERATOR)
        != value::FUNCTION_FLAG_ASYNC
    {
        return None;
    }
    let value::FunctionBody::Wrapper { entry, captures } = &func.body else {
        return None;
    };
    if !can_await_inline() {
        return None;
    }
    let argc = args.len() + usize::from(receiver.is_some());
    let exact = captures.is_empty()
        && func.flags & value::FUNCTION_FLAG_VARARGS == 0
        && func.arity == argc
        && argc <= INLINE_AWAIT_ARGS;
    let call = if exact {
        let mut bound = InlineCall::new(*entry, std::iter::empty())?;
        bound.argc = argc;
        let first = usize::from(receiver.is_some());
        bound.args[0] = receiver.unwrap_or(NONE);
        bound.args[first..argc].copy_from_slice(args);
        bound
    } else {
        INLINE_REQUESTED.with(|flag| flag.set(true));
        let coroutine = crate::core::methods::call_bound_generated(function, receiver, args);
        INLINE_REQUESTED.with(|flag| flag.set(false));
        match INLINE_CALL.with(Cell::take) {
            Some(call) => call,
            None if exc::pending() => return Some(NONE),
            None => return Some(await_value(coroutine)),
        }
    };
    Some(run_inline(&call))
}

/// `await f(args...)` for a statically resolved `async def` function: runs the
/// body here, or returns `None` when it needs a coroutine object.
pub(crate) fn await_entry(entry: usize, args: &[i64]) -> Option<i64> {
    if !can_await_inline() {
        return None;
    }
    InlineCall::new(entry, args.iter().copied()).map(|call| run_inline(&call))
}

/// Services the request stored in `ptr` at the top level (no enclosing fiber).
/// The request stays in the fiber object while it runs, so its tagged task
/// values stay reachable.
fn service_pending_request(ptr: *mut FiberState) {
    // SAFETY: `ptr` is a live, suspended fiber.
    let request = unsafe {
        match &(*ptr).request {
            Some(WaitRequest::Sleep(duration)) => Some(WaitRequest::Sleep(*duration)),
            Some(WaitRequest::Join(tasks)) => Some(WaitRequest::Join(tasks.clone())),
            None => None,
        }
    };
    match request {
        Some(WaitRequest::Sleep(duration)) => blocking_sleep(duration),
        Some(WaitRequest::Join(tasks)) => crate::modules::asyncio::drive_join_tasks(&tasks),
        None => {}
    }
    // SAFETY: the fiber is still suspended and owned by this thread.
    unsafe { (*ptr).request = None };
}

/// Parks for the collector while sleeping.
pub(crate) fn blocking_sleep(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    crate::heap::blocking_enter();
    std::thread::sleep(duration);
    crate::heap::blocking_leave();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(n: i64) -> i64 {
        value::encode_int(n).expect("representable")
    }

    fn generator(entry: extern "C" fn(*const i64) -> i64) -> i64 {
        exc::init();
        value::fiber_generator_new(entry as usize, "gen".to_string(), Vec::new())
            .expect("generator stack")
    }

    /// Builds an exception object and leaves no pending exception behind.
    fn exception(tag: u32, message: &str) -> i64 {
        exc::raise_with_message(tag, message);
        let value = exc::pending_value();
        exc::clear();
        value
    }

    extern "C" fn echoes_sent(_argv: *const i64) -> i64 {
        let received = yield_value(value::encode_int(1).expect("representable"));
        yield_value(received);
        NONE
    }

    extern "C" fn yields_once(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        NONE
    }

    /// Simulates generated code, which publishes an activation frame before
    /// its body runs and leaves it when the body returns.
    extern "C" fn yields_once_in_frame(_argv: *const i64) -> i64 {
        crate::abi::hydro_frame_enter(b"gen".as_ptr(), 3);
        yield_value(value::encode_int(1).expect("representable"));
        crate::abi::hydro_frame_leave();
        NONE
    }

    /// Simulates a body that does not catch the exception injected at its
    /// suspension point.
    extern "C" fn leaves_exception_pending(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        NONE
    }

    /// Simulates `except ValueError: yield 2`.
    extern "C" fn catches_and_yields(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        if exc::pending() {
            exc::clear();
        }
        yield_value(value::encode_int(2).expect("representable"));
        NONE
    }

    /// Simulates a `finally` block that yields while the generator is closing.
    extern "C" fn ignores_close(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        exc::clear();
        yield_value(value::encode_int(2).expect("representable"));
        NONE
    }

    /// Entry that releases the creation buffer and reports whether it was
    /// cleared before the body suspended.
    extern "C" fn reports_released_creation_args(argv: *const i64) -> i64 {
        note_creation_args(argv);
        // Emulates the target prologue: the values would be in frame locals.
        finish_creation_args_release();
        let empty = current_ptr().is_some_and(|ptr| unsafe { (*ptr).args.is_empty() });
        yield_value(value::encode_int(if empty { 1 } else { 0 }).expect("representable"));
        NONE
    }

    /// Entry that targets a foreign buffer: the fiber's own args must remain.
    extern "C" fn reports_foreign_buffer_ignored(_argv: *const i64) -> i64 {
        let foreign = int(0);
        note_creation_args(&foreign as *const i64);
        finish_creation_args_release();
        let kept = current_ptr().is_some_and(|ptr| unsafe { (*ptr).args.len() == 1 });
        yield_value(value::encode_int(if kept { 1 } else { 0 }).expect("representable"));
        NONE
    }

    #[test]
    fn pooled_stack_forgets_the_entry_frames_of_its_previous_owner() {
        let stack = AlignedStack::new(FIBER_STACK_SIZE).expect("stack");
        let low = stack.low();
        let word = (stack.high() - 0xd0) as *mut usize;
        // SAFETY: the word lies inside the mapping this test owns.
        unsafe { word.write(0x5a5a) };
        drop(stack);
        let reused = AlignedStack::new(FIBER_STACK_SIZE).expect("stack");
        assert_eq!(reused.low(), low, "the thread cache returns the last stack");
        // SAFETY: as above; the mapping is owned again.
        assert_eq!(unsafe { word.read() }, 0);
    }

    #[test]
    fn send_delivers_values_and_reports_stop_iteration() {
        let generator = generator(echoes_sent);
        assert!(!is_started(generator));

        assert_eq!(send_value(generator, NONE), int(1));
        assert!(is_started(generator));
        assert!(!exc::pending());

        assert_eq!(send_value(generator, int(5)), int(5));
        assert!(!exc::pending());

        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);

        exc::init();
        assert_eq!(send_value(generator, int(7)), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
    }

    #[test]
    fn send_rejects_a_value_to_a_just_started_generator() {
        let generator = generator(echoes_sent);
        assert_eq!(send_value(generator, int(5)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "can't send non-None value to a just-started generator"
        );
        // The rejected send must not start the body.
        assert!(!is_started(generator));
        exc::init();
        assert_eq!(send_value(generator, NONE), int(1));
    }

    #[test]
    fn first_start_releases_the_creation_argument_buffer() {
        exc::init();
        let argument = value::list_new(Vec::new());
        let generator = value::fiber_generator_new(
            reports_released_creation_args as *const () as usize,
            "gen".to_string(),
            vec![argument],
        )
        .expect("generator stack");
        let raw = fiber_ptr(generator).expect("fiber");
        // The buffer must stay alive until the body has copied the values.
        assert_eq!(unsafe { (*raw).args.len() }, 1);

        assert_eq!(send_value(generator, NONE), int(1));
        assert!(!exc::pending());
        // The entry hook ran inside the first resume, before it suspended.
        assert!(unsafe { (*raw).args.is_empty() });
    }

    #[test]
    fn a_foreign_argument_buffer_does_not_release_the_creation_args() {
        exc::init();
        let generator = value::fiber_generator_new(
            reports_foreign_buffer_ignored as *const () as usize,
            "gen".to_string(),
            vec![int(7)],
        )
        .expect("generator stack");
        assert_eq!(send_value(generator, NONE), int(1));
        assert!(!exc::pending());
    }

    /// Entry that reports whether the root set captured while it runs contains
    /// the fiber's own tagged handle and the caller frame that holds it.
    extern "C" fn reports_running_fiber_roots(_argv: *const i64) -> i64 {
        let snapshot = crate::gc::roots::snapshot_current();
        let handle = current_ptr()
            .map(|ptr| unsafe { (*ptr).self_tag })
            .unwrap_or(NONE);
        let in_caller_frame = snapshot.frames().iter().any(|frame| {
            (0..frame.used.min(frame.capacity)).any(|index| {
                // SAFETY: `frame_push` registered these slots for the frame's
                // whole lifetime, which includes this entry.
                let slot = unsafe { *frame.base.add(index) };
                slot == handle
            })
        });
        let ok = handle != NONE && in_caller_frame && snapshot.handles().contains(&handle);
        yield_value(value::encode_int(if ok { 1 } else { 0 }).expect("representable"));
        NONE
    }

    #[test]
    fn a_running_fiber_is_a_root_of_its_handle_and_caller_frame() {
        exc::init();
        let generator = value::fiber_generator_new(
            reports_running_fiber_roots as *const () as usize,
            "gen".to_string(),
            Vec::new(),
        )
        .expect("generator stack");
        // The generated resumer holds the only reference to the fiber while
        // its body runs; `frame_push` publishes that slot precisely.
        let mut caller_slots = [NONE; 2];
        let token = crate::gc::roots::frame_push(caller_slots.as_mut_ptr(), caller_slots.len());
        // SAFETY: `frame_push` registered slot 0 for the frame's lifetime and
        // only overwrites it during registration, which has already happened.
        // The collector reads the slot through `base`, so the write has no
        // Rust-level reader for the compiler to observe.
        unsafe { caller_slots.as_mut_ptr().write(generator) };
        assert_eq!(resume_value(generator), Some(false));
        roots::frame_pop(token);
        assert!(!exc::pending());
        assert_eq!(yielded_value(generator), int(1));
    }

    #[test]
    fn throw_into_a_just_started_generator_raises_without_running_the_body() {
        let generator = generator(yields_once);
        let thrown = exception(exc::VALUE_ERROR, "thrown");
        assert_eq!(throw_value(generator, thrown), NONE);
        assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(exc::pending_value(), thrown);
        assert!(is_done(generator));
        assert!(!is_started(generator));
    }

    #[test]
    fn throw_propagates_an_uncaught_exception() {
        let generator = generator(leaves_exception_pending);
        assert_eq!(send_value(generator, NONE), int(1));

        let thrown = exception(exc::VALUE_ERROR, "thrown");
        assert_eq!(throw_value(generator, thrown), NONE);
        assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(exc::pending_value(), thrown);
        assert!(is_done(generator));
    }

    #[test]
    fn throw_returns_the_value_yielded_by_the_handler() {
        let generator = generator(catches_and_yields);
        assert_eq!(send_value(generator, NONE), int(1));

        let thrown = exception(exc::VALUE_ERROR, "thrown");
        assert_eq!(throw_value(generator, thrown), int(2));
        assert!(!exc::pending());
        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
    }

    #[test]
    fn throw_rejects_non_exception_values() {
        let generator = generator(yields_once);
        assert_eq!(throw_value(generator, int(3)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "exceptions must be classes or instances deriving from BaseException, not int"
        );
        // The generator is untouched and still suspended.
        assert!(!is_done(generator));
        exc::init();
        assert_eq!(send_value(generator, NONE), int(1));
    }

    #[test]
    fn throw_rejects_a_class_that_is_not_an_exception() {
        exc::init();
        let generator = generator(yields_once);
        let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
        assert_eq!(throw_value(generator, plain), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "exceptions must be classes or instances deriving from BaseException, not type"
        );
        // Only an actual exception class is instantiated and thrown; a plain
        // class never reaches the generator.
        assert!(!is_done(generator));
        exc::init();
        assert_eq!(send_value(generator, NONE), int(1));
    }

    #[test]
    fn close_swallows_the_injected_generator_exit() {
        let generator = generator(yields_once);
        assert_eq!(send_value(generator, NONE), int(1));
        assert_eq!(close_value(generator), NONE);
        assert!(!exc::pending());
        assert!(is_done(generator));
        assert!(!has_error(generator));

        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
    }

    #[test]
    fn close_before_the_first_resume_just_marks_the_generator_done() {
        let generator = generator(yields_once);
        assert!(!is_started(generator));
        assert_eq!(close_value(generator), NONE);
        assert!(is_done(generator));
        assert!(!is_started(generator));
        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
    }

    /// Entry that reports which of its own root ranges are live while it runs.
    extern "C" fn reports_running_range(_argv: *const i64) -> i64 {
        let ptr = current_ptr().expect("running fiber");
        // SAFETY: `ptr` is the running fiber of this thread.
        let caller_live = unsafe { range_is_live(ptr, FiberRootKind::CallerRegisters) };
        let stack_live = unsafe { range_is_live(ptr, FiberRootKind::Stack) };
        let ok = caller_live && !stack_live;
        yield_value(value::encode_int(if ok { 1 } else { 0 }).expect("representable"));
        NONE
    }

    /// The collector must scan exactly the root ranges that are live for the
    /// current phase: a suspended fiber keeps its stack and its own saved
    /// registers, but the resumer's saved registers are stale (they typically
    /// hold the fiber's own handle and would make every abandoned generator
    /// immortal). A running fiber is the opposite: its resumer is the one
    /// suspended, so only `caller_ctx` holds live words.
    #[test]
    fn only_the_live_fiber_ranges_are_scanned() {
        let generator = generator(reports_running_range);
        // Running: `caller_ctx` is live, the fiber's own stack is the thread's
        // current stack and `ctx` is stale.
        assert_eq!(send_value(generator, NONE), int(1));
        assert!(!exc::pending());
        let raw = fiber_ptr(generator).expect("fiber");
        // SAFETY: `raw` is a live, suspended fiber of this thread.
        unsafe {
            assert!(range_is_live(raw, FiberRootKind::Stack));
            assert!(range_is_live(raw, FiberRootKind::Registers));
            assert!(!range_is_live(raw, FiberRootKind::CallerRegisters));
            let live_low = FiberState::live_stack_pointer(raw);
            let stack_low = (*raw).stack.low();
            let stack_high = (*raw).stack.high();
            assert!(
                live_low >= stack_low && live_low < stack_high,
                "suspended stack pointer {live_low:#x} outside {stack_low:#x}..{stack_high:#x}"
            );
        }
        assert_eq!(close_value(generator), NONE);
        // SAFETY: closing finished the body in place; the fiber is alive.
        unsafe {
            assert!(!range_is_live(raw, FiberRootKind::Stack));
            assert!(!range_is_live(raw, FiberRootKind::Registers));
            assert!(!range_is_live(raw, FiberRootKind::CallerRegisters));
        }
    }

    /// A closed generator releases its 1 MiB stack immediately instead of
    /// holding it until the collector reclaims the much smaller fiber cell.
    #[test]
    fn closing_a_generator_releases_its_stack() {
        let generator = generator(yields_once);
        assert_eq!(send_value(generator, NONE), int(1));
        let raw = fiber_ptr(generator).expect("fiber");
        // SAFETY: the fiber is live and suspended.
        assert!(!unsafe { (*raw).stack.is_released() });
        assert_eq!(close_value(generator), NONE);
        // SAFETY: the close finished the body; nothing runs on the stack.
        assert!(unsafe { (*raw).stack.is_released() });
    }

    #[test]
    fn yielding_while_closing_is_a_runtime_error() {
        let generator = generator(ignores_close);
        assert_eq!(send_value(generator, NONE), int(1));
        assert_eq!(close_value(generator), NONE);
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "generator ignored GeneratorExit"
        );
        assert!(is_done(generator));
    }

    extern "C" fn echoes_two_values(_argv: *const i64) -> i64 {
        let received = yield_value(value::encode_int(1).expect("representable"));
        yield_value(received);
        value::encode_int(7).expect("representable")
    }

    extern "C" fn delegates_to_sub(_argv: *const i64) -> i64 {
        let sub = value::fiber_generator_new(
            echoes_two_values as *const () as usize,
            "sub".to_string(),
            Vec::new(),
        )
        .expect("sub generator stack");
        yield_from_value(sub)
    }

    extern "C" fn delegates_to_list(_argv: *const i64) -> i64 {
        let items = value::list_new(vec![
            value::encode_int(1).expect("representable"),
            value::encode_int(2).expect("representable"),
        ]);
        yield_from_value(items)
    }

    #[test]
    fn yield_from_delegates_a_plain_iterator() {
        let generator = generator(delegates_to_list);
        assert_eq!(send_value(generator, NONE), int(1));
        assert_eq!(send_value(generator, NONE), int(2));
        // A plain iterator has no return value: `yield from` evaluates to
        // `None` and the outer body then finishes.
        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
    }

    #[test]
    fn yield_from_forwards_send_and_returns_the_delegate_result() {
        let generator = generator(delegates_to_sub);
        assert_eq!(send_value(generator, NONE), int(1));
        assert_eq!(send_value(generator, int(5)), int(5));
        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        assert_eq!(result_value(generator), int(7));
    }

    #[test]
    fn yield_from_rejects_send_to_a_plain_iterator() {
        let generator = generator(delegates_to_list);
        assert_eq!(send_value(generator, NONE), int(1));
        assert_eq!(send_value(generator, int(5)), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'iterator' object has no attribute 'send'"
        );
    }

    /// Body of the inner generator: reports the frame chain it observes.
    extern "C" fn inner_frame_probe(_argv: *const i64) -> i64 {
        exc::frame_enter_ptr(b"inner".as_ptr(), 5);
        let name = exc::frame_at(0).map(|frame| frame.code_name());
        let caller = exc::frame_at(1).map(|frame| frame.code_name());
        let chain_ends = exc::frame_at(2).is_none();
        exc::frame_leave();
        let mut items = Vec::new();
        let mut roots = Vec::new();
        for text in [name, caller] {
            let item = text.map(value::str_alloc).unwrap_or(NONE);
            roots.push(crate::heap::root_values(&[item]));
            items.push(item);
        }
        items.push(if chain_ends {
            value::TRUE
        } else {
            value::FALSE
        });
        let tuple = value::tuple_new(items);
        for root in roots.into_iter().rev() {
            crate::heap::release_roots(root);
        }
        tuple
    }

    /// Body of the outer generator: resumes the inner generator from its own
    /// activation, so both frames are live on different fiber stacks.
    extern "C" fn outer_frame_probe(_argv: *const i64) -> i64 {
        exc::frame_enter_ptr(b"outer".as_ptr(), 5);
        let inner = value::fiber_generator_new(
            inner_frame_probe as *const () as usize,
            "inner".to_string(),
            Vec::new(),
        )
        .expect("inner generator stack");
        let token = crate::heap::root_values(&[inner]);
        send_value(inner, NONE);
        if exc::pending() {
            exc::clear();
        }
        let result = result_value(inner);
        crate::heap::release_roots(token);
        exc::frame_leave();
        result
    }

    #[test]
    fn nested_resume_exposes_one_frame_chain() {
        let outer = generator(outer_frame_probe);
        send_value(outer, NONE);
        if exc::pending() {
            exc::clear();
        }
        let items = value::as_tuple(result_value(outer)).expect("probe tuple");
        assert_eq!(items.len(), 3);
        // The inner fiber sees its own activation first, then the resumer's:
        // CPython's per-thread frame stack crosses the `next()` boundary.
        assert_eq!(value::as_str(items[0]), Some("inner"));
        assert_eq!(value::as_str(items[1]), Some("outer"));
        assert_eq!(items[2], value::TRUE);
        // The outer chain is gone once the inner fiber finished.
        assert!(exc::frame_at(0).is_none());
    }

    /// Reports `gi_running` from inside the body and verifies that a
    /// re-entrant `send()` is refused without disturbing the resume.
    extern "C" fn reports_running(argv: *const i64) -> i64 {
        // SAFETY: the test passes the generator itself as `argv[0]`.
        let generator = unsafe { *argv };
        let running = is_running(generator);
        let _ = send_value(generator, NONE);
        let refused = exc::pending_tag() == VALUE_ERROR as i64;
        let message = value::to_string(exc::pending_value());
        let _ = exc::clear();
        let text = value::str_alloc(message);
        let roots = crate::heap::root_values(&[text]);
        let tuple = value::tuple_new(vec![
            value::bool_value(running),
            value::bool_value(refused),
            text,
        ]);
        crate::heap::release_roots(roots);
        yield_value(tuple)
    }

    #[test]
    fn running_state_and_reentrant_resume_match_cpython() {
        let generator = generator(reports_running);
        // The body needs a handle to itself to call `is_running`/`send`.
        // SAFETY: the fiber is live and `args` is read only when it resumes.
        unsafe { (*fiber_ptr(generator).expect("fiber")).args.push(generator) };

        assert!(!is_running(generator));
        let observed = send_value(generator, NONE);
        assert!(!exc::pending());
        let items = value::as_tuple(observed).expect("probe tuple");
        assert_eq!(items[0], value::TRUE, "gi_running is true in the body");
        assert_eq!(items[1], value::TRUE, "a re-entrant send raises ValueError");
        assert_eq!(value::as_str(items[2]), Some("generator already executing"));
        assert!(!is_running(generator));

        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        assert!(!is_running(generator));
    }

    #[test]
    fn yieldfrom_tracks_the_active_delegate_iterator() {
        let generator = generator(delegates_to_list);
        assert_eq!(yieldfrom_value(generator), NONE);

        assert_eq!(send_value(generator, NONE), int(1));
        let delegate = yieldfrom_value(generator);
        assert!(
            value::as_iter(delegate).is_some(),
            "the delegate is the iterator `iter_of` built"
        );

        assert_eq!(send_value(generator, NONE), int(2));
        assert_eq!(yieldfrom_value(generator), delegate);

        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        assert_eq!(yieldfrom_value(generator), NONE);
    }

    #[test]
    fn yieldfrom_tracks_the_active_delegate_generator() {
        let generator = generator(delegates_to_sub);
        assert_eq!(send_value(generator, NONE), int(1));
        let delegate = yieldfrom_value(generator);
        assert_eq!(
            value::as_fiber(delegate).map(|fiber| fiber.name.as_str()),
            Some("sub")
        );

        assert_eq!(send_value(generator, int(5)), int(5));
        assert_eq!(yieldfrom_value(generator), delegate);

        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        assert_eq!(yieldfrom_value(generator), NONE);
    }

    /// Frame probe for a generator that delegates with `yield from`.
    extern "C" fn delegated_frame_probe(_argv: *const i64) -> i64 {
        exc::frame_enter_ptr(b"outer".as_ptr(), 5);
        let inner = value::fiber_generator_new(
            inner_frame_probe as *const () as usize,
            "inner".to_string(),
            Vec::new(),
        )
        .expect("inner generator stack");
        let token = crate::heap::root_values(&[inner]);
        let result = yield_from_value(inner);
        // Suspend with the delegation result so the caller can inspect the
        // chain while the outer activation is still live.
        let _ = yield_value(result);
        crate::heap::release_roots(token);
        exc::frame_leave();
        NONE
    }

    #[test]
    fn yield_from_keeps_the_delegator_frame_visible() {
        let outer = generator(delegated_frame_probe);
        let result = send_value(outer, NONE);
        assert!(!exc::pending());
        let items = value::as_tuple(result).expect("probe tuple");
        assert_eq!(items.len(), 3);
        // The delegate sees its own activation, then the delegating
        // generator's: `yield from` must not hide the delegator.
        assert_eq!(value::as_str(items[0]), Some("inner"));
        assert_eq!(value::as_str(items[1]), Some("outer"));
        assert_eq!(items[2], value::TRUE);
        // Delegation has finished by the time the outer body yields.
        assert_eq!(yieldfrom_value(outer), NONE);

        assert_eq!(send_value(outer, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
    }

    /// Reports its own activation frame from inside the body.
    extern "C" fn reports_frame(argv: *const i64) -> i64 {
        exc::frame_enter_ptr(b"framed".as_ptr(), 6);
        // SAFETY: the test passes the generator itself as `argv[0]`.
        let generator = unsafe { *argv };
        let frame = frame_value(generator);
        let name = value::as_frame(frame).map(|state| state.data.code_name());
        let running = value::bool_value(name.as_deref() == Some("framed"));
        yield_value(running);
        exc::frame_leave();
        NONE
    }

    #[test]
    fn gi_frame_reports_the_live_activation() {
        let generator = generator(reports_frame);
        // SAFETY: the fiber is live and `args` is read only when it resumes.
        unsafe { (*fiber_ptr(generator).expect("fiber")).args.push(generator) };

        assert_eq!(send_value(generator, NONE), value::TRUE);
        // While suspended the frame is still observable; its caller link is
        // detached exactly like CPython's suspended generator frame.
        let frame = frame_value(generator);
        let state = value::as_frame(frame).expect("suspended gi_frame");
        assert_eq!(state.data.code_name(), "framed");
        assert_eq!(exc::frame_attr(frame, "f_back"), Some(NONE));

        assert_eq!(send_value(generator, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        assert_eq!(frame_value(generator), NONE);
    }

    #[test]
    fn gi_code_is_derived_and_cached() {
        let generator = generator(yields_once);
        let code = code_value(generator);
        assert_eq!(
            exc::code_attr(code, "co_name").and_then(value::as_str),
            Some("gen")
        );
        let flags = exc::code_attr(code, "co_flags").and_then(value::as_integer);
        assert_eq!(
            flags.map(|flags| flags & i64::from(CO_GENERATOR)),
            Some(i64::from(CO_GENERATOR))
        );
        assert_eq!(code_value(generator), code);
    }

    /// Coroutine body: yields once, then returns.
    extern "C" fn coroutine_yields(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        NONE
    }

    /// Coroutine body that runs to completion without suspending.
    extern "C" fn coroutine_returns(_argv: *const i64) -> i64 {
        NONE
    }

    #[test]
    fn coroutine_send_and_close_follow_the_coroutine_protocol() {
        exc::init();
        let coroutine = value::fiber_coroutine_new(
            coroutine_returns as *const () as usize,
            "coro".to_string(),
            Vec::new(),
        )
        .expect("coroutine stack");
        // A coroutine that reaches its body end is exhausted: the resume
        // raises StopIteration, and every later resume refuses with CPython's
        // wording.
        assert_eq!(send_value(coroutine, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        exc::init();
        assert_eq!(send_value(coroutine, NONE), NONE);
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "cannot reuse already awaited coroutine"
        );

        // `close()` on an unstarted coroutine marks it done without running
        // the body; closing again is a no-op.
        exc::init();
        let other = value::fiber_coroutine_new(
            coroutine_returns as *const () as usize,
            "coro".to_string(),
            Vec::new(),
        )
        .expect("coroutine stack");
        assert!(!is_done(other));
        assert_eq!(close_value(other), NONE);
        assert!(!exc::pending());
        assert!(is_done(other));
        exc::init();
        assert_eq!(close_value(other), NONE);
        assert!(!exc::pending());
    }

    /// Async-generator body: yields one item, then returns.
    extern "C" fn async_generator_yields_once(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        NONE
    }

    #[test]
    fn async_generator_aclose_awaitable_runs_the_close() {
        exc::init();
        let agen = value::fiber_async_generator_new(
            async_generator_yields_once as *const () as usize,
            "agen".to_string(),
            Vec::new(),
        )
        .expect("async generator stack");
        // Advance the async generator through an `asend()` awaitable: its own
        // yield is reported as `StopIteration(item)`.
        let asend = asend_value(agen, NONE);
        let none = NONE;
        assert_eq!(
            crate::core::methods::call(asend, b"send".as_ptr(), 4, 1, &none as *const i64),
            NONE
        );
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        exc::init();

        // `aclose()` is an awaitable that completes with a bare
        // `StopIteration` when sent into, and actually closes the generator.
        let close = aclose_value(agen);
        assert_eq!(
            crate::core::methods::call(close, b"send".as_ptr(), 4, 1, &none as *const i64),
            NONE
        );
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        assert!(
            is_done(agen),
            "aclose ran the finally-free body to completion"
        );
        exc::init();

        // Awaiting a second `aclose()` awaitable is a normal completion.
        let again = aclose_value(agen);
        assert_eq!(await_value(again), NONE);
        assert!(!exc::pending());
    }

    /// Async-generator body that catches the injected `GeneratorExit` and
    /// yields again, ignoring the close (CPython reports a `RuntimeError`).
    extern "C" fn async_generator_ignores_close(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        if exc::pending() {
            exc::clear();
        }
        yield_value(value::encode_int(2).expect("representable"));
        NONE
    }

    fn async_generator(entry: extern "C" fn(*const i64) -> i64) -> i64 {
        exc::init();
        value::fiber_async_generator_new(
            entry as *const () as usize,
            "agen".to_string(),
            Vec::new(),
        )
        .expect("async generator stack")
    }

    #[test]
    fn async_generator_rejects_a_non_none_first_send() {
        let agen = async_generator(async_generator_yields_once);
        let step = async_gen_step(agen, int(100), NONE, false);
        match step {
            AsyncGenStep::Failed(error) => {
                assert_eq!(
                    value::exception_data(error).map(|data| data.tag),
                    Some(TYPE_ERROR)
                );
                assert_eq!(
                    value::to_string(error),
                    "can't send non-None value to a just-started async generator"
                );
            }
            _ => panic!("expected a failed async-generator step"),
        }
        assert!(!is_started(agen));
        assert!(!is_done(agen));
    }

    #[test]
    fn async_generator_reports_an_ignored_generator_exit() {
        let agen = async_generator(async_generator_ignores_close);
        match async_gen_step(agen, NONE, NONE, false) {
            AsyncGenStep::Item(item) => assert_eq!(item, int(1)),
            _ => panic!("expected the first item"),
        }

        let exit = exception(exc::GENERATOR_EXIT, "");
        match async_gen_step(agen, NONE, exit, true) {
            AsyncGenStep::Failed(error) => {
                assert_eq!(
                    value::exception_data(error).map(|data| data.tag),
                    Some(RUNTIME_ERROR)
                );
                assert_eq!(
                    value::to_string(error),
                    "async generator ignored GeneratorExit"
                );
            }
            _ => panic!("expected the ignored close to fail the awaitable"),
        }
        // The generator yielded while the close was in progress; CPython
        // leaves it suspended there (it is not marked done).
        assert!(!is_done(agen));
    }

    /// `__await__` of a deliberately invalid awaitable: returns an `int`.
    extern "C" fn awaitable_returns_int(_argv: *const i64) -> i64 {
        value::encode_int(1).expect("representable")
    }

    /// Delegate body: yields `1`, then returns `7`.
    extern "C" fn delegate_yields_and_returns(_argv: *const i64) -> i64 {
        yield_value(value::encode_int(1).expect("representable"));
        value::encode_int(7).expect("representable")
    }

    /// `__await__` returning a fresh iterator (a generator fiber).
    extern "C" fn awaitable_returns_iterator(_argv: *const i64) -> i64 {
        value::fiber_generator_new(
            delegate_yields_and_returns as *const () as usize,
            "delegate".to_string(),
            Vec::new(),
        )
        .expect("generator stack")
    }

    /// Coroutine body that awaits the object passed as its only argument.
    extern "C" fn awaits_argument(argv: *const i64) -> i64 {
        // SAFETY: the fiber entry receives the copied argument slots.
        let awaitable = unsafe { *argv };
        await_value(awaitable)
    }

    /// Builds `class Awaitable: def __await__(self): <entry>(self)`.
    fn awaitable_class(entry: extern "C" fn(*const i64) -> i64) -> i64 {
        let function = value::native_function_new("test", "__await__", usize::MAX);
        value::function_set_signature(
            function,
            vec![value::ParamMeta {
                name: "self".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            }],
        );
        value::function_set_full_entry(function, entry as *const () as usize);
        value::class_new_full(
            "Awaitable".to_string(),
            NONE,
            vec![(
                "__await__".to_string(),
                function,
                hydro_ir::MethodKind::Normal,
            )],
            Vec::new(),
        )
    }

    #[test]
    fn await_dispatches_to_a_custom_awaitable_iterator() {
        exc::init();
        let class = awaitable_class(awaitable_returns_iterator);
        let awaitable = value::instance_new(class);
        let coroutine = value::fiber_coroutine_new(
            awaits_argument as *const () as usize,
            "foo".to_string(),
            vec![awaitable],
        )
        .expect("coroutine stack");

        // The delegate's first item suspends the coroutine as an `await`
        // yield, exactly like `foo().send(None) == 1` in test_coroutines.
        assert_eq!(send_value(coroutine, NONE), int(1));
        assert!(!exc::pending());
        // The delegate then returns 7; the await expression evaluates to it
        // and the coroutine completes with that value.
        assert_eq!(send_value(coroutine, NONE), NONE);
        assert_eq!(exc::pending_tag(), STOP_ITERATION as i64);
        let exception = exc::pending_value();
        assert_eq!(
            exc::exception_attr(exception, "value"),
            Some(int(7)),
            "the coroutine returns the __await__ iterator's value"
        );
        exc::clear();
    }

    #[test]
    fn unstarted_generator_reports_a_frame_and_protocol_methods() {
        exc::init();
        let generator = generator(yields_once);
        // CPython allocates the frame at creation: `gi_frame` is already a
        // frame with no caller, and `close` is a visible attribute.
        let frame = frame_value(generator);
        assert!(
            value::as_frame(frame).is_some(),
            "created generator has a frame"
        );
        assert_eq!(exc::frame_attr(frame, "f_back"), Some(NONE));
        assert!(has_protocol_attr(generator, "close"));
        assert!(has_protocol_attr(generator, "send"));
        assert!(!has_protocol_attr(generator, "asend"));
        let close = protocol_attr(generator, "close").expect("bound close");
        assert_eq!(
            crate::core::builtins::call(close, 0, std::ptr::null()),
            NONE
        );
        assert!(!exc::pending());
        assert_eq!(frame_value(generator), NONE, "close clears gi_frame");
    }

    #[test]
    fn await_rejects_a_plain_generator_but_accepts_a_marked_one() {
        exc::init();
        let generator = generator(yields_once);
        assert_eq!(await_value(generator), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "'generator' object can't be awaited"
        );
        exc::clear();
        // `@types.coroutine` is a generator-based coroutine, which the
        // await machinery accepts.
        mark_iterable_coroutine(generator);
        // SAFETY: `generator` is a live fiber value.
        unsafe {
            assert!((*fiber_ptr(generator).expect("live fiber")).iterable_coroutine);
        }
        assert_eq!(close_value(generator), NONE);
        assert!(!exc::pending());
    }

    #[test]
    fn close_releases_finished_arguments_and_frame() {
        exc::init();
        let generator = value::fiber_generator_new(
            yields_once_in_frame as *const () as usize,
            "gen".to_string(),
            vec![int(42)],
        )
        .expect("generator stack");
        assert_eq!(send_value(generator, NONE), int(1));
        assert!(
            frame_value(generator) != NONE,
            "suspended generator has a frame"
        );
        assert_eq!(close_value(generator), NONE);
        assert!(!exc::pending());
        assert_eq!(frame_value(generator), NONE);
        // SAFETY: `generator` is a live fiber value.
        unsafe {
            assert!(
                (*fiber_ptr(generator).expect("live fiber")).args.is_empty(),
                "close releases the parameter values"
            );
        }
    }

    #[test]
    fn await_rejects_a_non_iterator_await_result() {
        exc::init();
        let class = awaitable_class(awaitable_returns_int);
        let awaitable = value::instance_new(class);
        assert_eq!(await_value(awaitable), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "__await__() returned non-iterator of type 'int'"
        );
    }
}
