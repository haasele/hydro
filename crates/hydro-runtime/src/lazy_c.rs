//! Run-time loading of optional system libraries (see `lazy_c_lib!`).

use std::ffi::CString;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Resolves `symbol` (NUL-terminated) from the first library in `libs` that
/// opens, caching the address in `cache`. A missing library or symbol aborts
/// with a message: the symbol was a link-time dependency before, so the
/// caller has no error path to return through.
pub(crate) fn symbol(libs: &[&str], symbol: &'static str, cache: &AtomicUsize) -> usize {
    let cached = cache.load(Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    let address = lookup(libs, symbol);
    cache.store(address, Ordering::Release);
    address
}

fn lookup(libs: &[&str], symbol: &str) -> usize {
    for lib in libs {
        let Ok(name) = CString::new(*lib) else {
            continue;
        };
        // SAFETY: `name` is a valid C string; the handle is intentionally kept
        // open for the life of the process.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            continue;
        }
        // SAFETY: `symbol` ends in NUL (the macro appends it).
        let address = unsafe { libc::dlsym(handle, symbol.as_ptr().cast()) };
        if !address.is_null() {
            return address as usize;
        }
    }
    eprintln!(
        "hydro: cannot load {} from any of {:?}; install the system library",
        symbol.trim_end_matches('\0'),
        libs
    );
    std::process::abort()
}

/// Reads a `[c_int; 3]` data symbol (gdbm's `gdbm_version_number`).
pub(crate) fn int3(
    libs: &[&str],
    symbol: &'static str,
    cache: &AtomicUsize,
) -> [std::os::raw::c_int; 3] {
    let address = self::symbol(libs, symbol, cache);
    // SAFETY: the symbol is a three-element `int` array in the library.
    unsafe { *(address as *const [std::os::raw::c_int; 3]) }
}
