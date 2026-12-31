//! Memory that garbage keeps alive outside the collector's heap.
//!
//! The collector counts objects, and an object is small. What it owns need not
//! be: the buffer of a large `bytes` or `list`, the stack of a suspended
//! generator, the state of a C codec. A loop that replaces one such object at
//! a time would pin gigabytes before the object count triggers a collection.
//! [`bytes`] is the sum the collector compares with its last collection
//! instead (see `HeapState::collection_due`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

/// Allocations below this size are not worth an atomic update; objects that
/// own only small buffers are covered by the object count.
const LARGE: usize = 64 * 1024;

static EXTERNAL_BYTES: AtomicU64 = AtomicU64::new(0);

/// Bytes currently held outside the heap: large Rust allocations, fiber stacks
/// and what [`add`] announced.
#[inline]
pub(crate) fn bytes() -> u64 {
    EXTERNAL_BYTES
        .load(Ordering::Relaxed)
        .wrapping_add(crate::core::fiber::live_stack_bytes())
}

/// Announces memory a C library allocated for an object.
pub(crate) fn add(bytes: u64) {
    EXTERNAL_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

/// Takes back what [`add`] announced.
pub(crate) fn remove(bytes: u64) {
    EXTERNAL_BYTES.fetch_sub(bytes, Ordering::Relaxed);
}

/// The system allocator, counting [`LARGE`] allocations in [`bytes`].
struct Counting;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[inline]
fn counted(size: usize) -> u64 {
    if size >= LARGE {
        size as u64
    } else {
        0
    }
}

// SAFETY: every method forwards to `System` with unchanged arguments; the
// counter does not affect the returned memory.
unsafe impl GlobalAlloc for Counting {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc`.
        let block = unsafe { System.alloc(layout) };
        if layout.size() >= LARGE && !block.is_null() {
            add(counted(layout.size()));
        }
        block
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`.
        let block = unsafe { System.alloc_zeroed(layout) };
        if layout.size() >= LARGE && !block.is_null() {
            add(counted(layout.size()));
        }
        block
    }

    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `GlobalAlloc::dealloc`.
        unsafe { System.dealloc(block, layout) };
        if layout.size() >= LARGE {
            remove(counted(layout.size()));
        }
    }

    #[inline]
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::realloc`.
        let moved = unsafe { System.realloc(block, layout, size) };
        if (layout.size() >= LARGE || size >= LARGE) && !moved.is_null() {
            add(counted(size));
            remove(counted(layout.size()));
        }
        moved
    }
}
