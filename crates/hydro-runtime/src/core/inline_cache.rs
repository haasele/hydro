//! Per-call-site inline caches for attribute reads, attribute writes and
//! method calls on plain class instances.
//!
//! Attribute sites have two independent halves: one for instances that keep
//! their attributes in the class's inline shape and one for instances that
//! outgrew it, whose generic table is entered at a remembered position that
//! is verified against the name.
//!
//! Generated code owns one zero-initialised [`SiteCache`] per site and passes
//! its address to the `hydro_*_ic` entry points. Everything special (hooks,
//! descriptors, reserved payloads, a materialised `__dict__`)
//! misses and takes the ordinary path, which stays the single definition of
//! the semantics.
//!
//! A hit requires the same class *and* the same class epoch. Every class
//! mutation, `function.__code__` assignment and collection bumps the epoch, so
//! a cached class address, slot or method can never outlive what it describes.
//!
//! Attribute reads are also inlined by codegen, which reads `class`, `epoch`
//! and `payload` directly; their offsets are part of that contract.

use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};

use crate::core::value::{self, NONE};
use crate::core::{builtins, exc, methods, native_fast};

/// A site that keeps changing class stops refilling after this many changes:
/// a polymorphic site would otherwise pay the fill on every execution.
const MAX_CLASS_CHANGES: usize = 32;

/// Positional slots (receiver included) of a cached direct method call.
const MAX_METHOD_ARGS: usize = 8;

/// Marks [`SiteCache::shape`] of a method site that holds a native handler;
/// the low bytes are then its minimum and maximum argument counts. The bit lies
/// outside the arity a generated method can have.
const NATIVE_SITE: u64 = 1 << 31;

/// One call site's cache. The meaning of `payload` depends on the site: the
/// byte offset of the value inside the instance payload (read), the inline
/// slot index (write) or the function value (method call). Attribute sites use
/// the method fields for their generic half, see [`SiteCache::generic_hint`].
#[repr(C)]
pub struct SiteCache {
    class: AtomicI64,
    epoch: AtomicU64,
    payload: AtomicI64,
    /// Method sites: generated entry point of the function.
    entry: AtomicUsize,
    /// Method sites: class whose body defines the function.
    defining: AtomicI64,
    /// Method sites: arity in the low 32 bits, shape length above.
    shape: AtomicU64,
    changes: AtomicUsize,
    /// Wrapper of a generated method or property getter that can be called
    /// without announcing the call first (see
    /// [`value::FUNCTION_FLAG_SELF_CONTAINED`]), or 0. A property uses the
    /// generic half of its attribute site.
    direct: AtomicUsize,
}

/// Size of the zeroed data object codegen reserves per site.
pub const SITE_CACHE_SIZE: usize = 64;

const _: () = assert!(std::mem::size_of::<SiteCache>() == SITE_CACHE_SIZE);
const _: () = assert!(std::mem::offset_of!(SiteCache, class) == 0);
const _: () = assert!(std::mem::offset_of!(SiteCache, epoch) == 8);
const _: () = assert!(std::mem::offset_of!(SiteCache, payload) == 16);

impl SiteCache {
    #[inline(always)]
    fn matches(&self, class: i64) -> bool {
        self.class.load(Ordering::Acquire) == class
            && self.epoch.load(Ordering::Relaxed) == value::class_epoch()
    }

    /// Whether this site may be filled for `class` now.
    ///
    /// Several threads can execute one site. While the heap is shared a site
    /// therefore keeps the class it already describes, and
    /// [`SiteCache::publish`] only refreshes its epoch.
    fn accepts(&self, class: i64) -> bool {
        let current = self.class.load(Ordering::Acquire);
        if current == class {
            return true;
        }
        if crate::heap::is_shared() {
            return false;
        }
        current == 0 || self.changes.fetch_add(1, Ordering::Relaxed) < MAX_CLASS_CHANGES
    }

    /// Position to try in the generic table of an instance of `class`.
    #[inline(always)]
    fn generic_hint(&self, class: i64) -> Option<usize> {
        self.generic_matches(class)
            .then(|| self.entry.load(Ordering::Relaxed))
    }

    #[inline(always)]
    fn generic_matches(&self, class: i64) -> bool {
        self.defining.load(Ordering::Acquire) == class
            && self.shape.load(Ordering::Relaxed) == value::class_epoch()
    }

    /// Remembers the getter of property `obj.name` for `class`.
    fn publish_getter(&self, class: i64, epoch: u64, wrapper: usize) {
        if crate::heap::is_shared() {
            if self.defining.load(Ordering::Acquire) == class
                && self.direct.load(Ordering::Relaxed) == wrapper
            {
                self.shape.store(epoch, Ordering::Release);
            }
            return;
        }
        self.direct.store(wrapper, Ordering::Relaxed);
        self.shape.store(epoch, Ordering::Relaxed);
        self.defining.store(class, Ordering::Release);
    }

    /// Remembers where an attribute site finds its value. `payload` translates
    /// an inline slot into what the site stores for it.
    fn publish_slot(
        &self,
        class: i64,
        epoch: u64,
        slot: methods::CacheableSlot,
        payload: impl FnOnce(usize) -> i64,
    ) {
        let shared = crate::heap::is_shared();
        match slot {
            methods::CacheableSlot::Inline(slot) => {
                let payload = payload(slot);
                if shared {
                    if self.class.load(Ordering::Acquire) == class
                        && self.payload.load(Ordering::Relaxed) == payload
                    {
                        self.epoch.store(epoch, Ordering::Release);
                    }
                    return;
                }
                self.payload.store(payload, Ordering::Relaxed);
                self.epoch.store(epoch, Ordering::Relaxed);
                self.class.store(class, Ordering::Release);
            }
            methods::CacheableSlot::Generic(position) => {
                if shared {
                    if self.defining.load(Ordering::Acquire) == class
                        && self.direct.load(Ordering::Relaxed) == 0
                    {
                        // Only a hint: readers verify the name.
                        self.entry.store(position, Ordering::Relaxed);
                        self.shape.store(epoch, Ordering::Release);
                    }
                    return;
                }
                self.direct.store(0, Ordering::Relaxed);
                self.entry.store(position, Ordering::Relaxed);
                self.shape.store(epoch, Ordering::Relaxed);
                self.defining.store(class, Ordering::Release);
            }
        }
    }

    /// Whether a site is still worth filling: changed classes and receivers
    /// that cannot be cached share one budget.
    fn may_fill(&self) -> bool {
        self.changes.load(Ordering::Relaxed) < MAX_CLASS_CHANGES
    }

    /// Whether an attribute site may be filled for `class` now.
    fn accepts_slot(&self, class: i64) -> bool {
        self.defining.load(Ordering::Acquire) == class || self.accepts(class)
    }

    /// Whether a method site holds a native handler for builtin `obj`.
    #[inline(always)]
    fn native_builtin(&self, obj: i64) -> bool {
        native_fast::site_kind_key(obj).is_some_and(|key| self.class.load(Ordering::Acquire) == key)
    }

    /// Calls the native handler of a method site whose receiver was checked.
    /// `None` leaves the call, including every diagnostic, to the generic path.
    ///
    /// # Safety
    /// `argv` holds `argc` readable values.
    #[inline]
    unsafe fn call_native(&self, obj: i64, argc: usize, argv: *const i64) -> Option<i64> {
        let shape = self.shape.load(Ordering::Relaxed);
        let (min_args, max_args) = ((shape & 0xff) as usize, (shape >> 8 & 0xff) as usize);
        if shape & NATIVE_SITE == 0 || argc < min_args || argc > max_args {
            return None;
        }
        // SAFETY: a native site stores a `NativeFastHandler` in `entry`.
        let handler = unsafe {
            std::mem::transmute::<usize, native_fast::NativeFastHandler>(
                self.entry.load(Ordering::Relaxed),
            )
        };
        let args = if argc == 0 {
            &[][..]
        } else {
            // SAFETY: forwarded from the caller.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        handler(obj, args)
    }

    #[allow(clippy::too_many_arguments)]
    fn publish(
        &self,
        class: i64,
        epoch: u64,
        payload: i64,
        entry: usize,
        defining: i64,
        shape: u64,
        direct: usize,
    ) {
        if crate::heap::is_shared() {
            let same = self.class.load(Ordering::Acquire) == class
                && self.payload.load(Ordering::Relaxed) == payload
                && self.entry.load(Ordering::Relaxed) == entry
                && self.defining.load(Ordering::Relaxed) == defining
                && self.shape.load(Ordering::Relaxed) == shape
                && self.direct.load(Ordering::Relaxed) == direct;
            if same {
                self.epoch.store(epoch, Ordering::Release);
            }
            return;
        }
        self.payload.store(payload, Ordering::Relaxed);
        self.entry.store(entry, Ordering::Relaxed);
        self.defining.store(defining, Ordering::Relaxed);
        self.shape.store(shape, Ordering::Relaxed);
        self.direct.store(direct, Ordering::Relaxed);
        self.epoch.store(epoch, Ordering::Relaxed);
        self.class.store(class, Ordering::Release);
    }
}

/// # Safety
/// A non-null `cache` must be the site's zero-initialised, 8-byte aligned data
/// object, which lives as long as the generated module.
unsafe fn site<'a>(cache: *const SiteCache) -> Option<&'a SiteCache> {
    // SAFETY: forwarded from the caller.
    unsafe { cache.as_ref() }
}

/// # Safety
/// `name..name + len` must be readable; the bytes are static module data.
unsafe fn name_bytes<'a>(name: *const u8, len: usize) -> Option<&'a [u8]> {
    if name.is_null() || len == 0 || len > isize::MAX as usize {
        return None;
    }
    // SAFETY: forwarded from the caller.
    Some(unsafe { std::slice::from_raw_parts(name, len) })
}

/// Names with their own lookup rules (`__class__`, `__dict__`, `__doc__`, ...)
/// are never cached.
fn cacheable_name(bytes: &[u8]) -> bool {
    !bytes.starts_with(b"__") && bytes[0] != 0
}

/// Method calls additionally cache the context-manager protocol: every `with`
/// statement calls these two, and they follow the ordinary method lookup.
fn cacheable_method_name(bytes: &[u8]) -> bool {
    cacheable_name(bytes) || matches!(bytes, b"__enter__" | b"__exit__")
}

/// `obj.name`, filling `cache` for the inlined read.
///
/// # Safety
/// See [`site`] and [`name_bytes`].
pub(crate) unsafe fn getattr(
    obj: i64,
    name: *const u8,
    len: usize,
    cache: *const SiteCache,
) -> i64 {
    // SAFETY: forwarded from the caller.
    if let (Some(site), Some(state)) = (unsafe { site(cache) }, value::as_instance(obj)) {
        if site.generic_matches(state.class) {
            let getter = site.direct.load(Ordering::Relaxed);
            if getter != 0 {
                return builtins::call_wrapper(getter, &[obj]);
            }
            let position = site.entry.load(Ordering::Relaxed);
            // SAFETY: forwarded from the caller.
            if let Some(value) = unsafe { name_bytes(name, len) }
                .and_then(|bytes| state.attrs.load_cached_position(position, bytes))
            {
                return value;
            }
        }
    }
    if let Some(data) = value::as_complex(obj) {
        // SAFETY: forwarded from the caller.
        match unsafe { name_bytes(name, len) } {
            Some(b"real") => return value::float_new(data.real),
            Some(b"imag") => return value::float_new(data.imag),
            _ => {}
        }
    }
    let result = methods::getattr(obj, name, len);
    // SAFETY: forwarded from the caller.
    let (Some(cache), Some(bytes)) = (unsafe { site(cache) }, unsafe { name_bytes(name, len) })
    else {
        return result;
    };
    if let Some(state) = value::as_instance(obj) {
        if !exc::pending() && cacheable_name(bytes) && cache.accepts_slot(state.class) {
            let epoch = value::class_epoch();
            if let Some(getter) = methods::cacheable_getter(obj, state, bytes, name as usize) {
                cache.publish_getter(state.class, epoch, getter);
            } else if let Some(slot) =
                methods::cacheable_read_slot(obj, state, bytes, name as usize)
            {
                cache.publish_slot(state.class, epoch, slot, |slot| {
                    value::instance_slot_offset(slot) as i64
                });
            }
        }
    }
    result
}

/// `obj.name = new_value`.
///
/// # Safety
/// See [`site`] and [`name_bytes`].
#[inline]
pub(crate) unsafe fn setattr(
    obj: i64,
    name: *const u8,
    len: usize,
    new_value: i64,
    cache: *const SiteCache,
) -> i64 {
    // SAFETY: forwarded from the caller.
    if let (Some(site), Some(state)) = (unsafe { site(cache) }, value::as_instance(obj)) {
        if site.matches(state.class) {
            let slot = site.payload.load(Ordering::Relaxed) as usize;
            if state.attrs.store_cached_slot(obj, slot, new_value) {
                return NONE;
            }
        }
        if let Some(position) = site.generic_hint(state.class) {
            // SAFETY: forwarded from the caller.
            if unsafe { name_bytes(name, len) }.is_some_and(|bytes| {
                state
                    .attrs
                    .store_cached_position(obj, position, bytes, new_value)
            }) {
                return NONE;
            }
        }
    }
    // SAFETY: forwarded from the caller.
    unsafe { setattr_miss(obj, name, len, new_value, cache) }
}

#[inline(never)]
unsafe fn setattr_miss(
    obj: i64,
    name: *const u8,
    len: usize,
    new_value: i64,
    cache: *const SiteCache,
) -> i64 {
    let result = methods::setattr(obj, name, len, new_value);
    // SAFETY: forwarded from the caller.
    let (Some(cache), Some(bytes)) = (unsafe { site(cache) }, unsafe { name_bytes(name, len) })
    else {
        return result;
    };
    if let Some(state) = value::as_instance(obj) {
        if !exc::pending() && cacheable_name(bytes) && cache.accepts_slot(state.class) {
            let epoch = value::class_epoch();
            if let Some(slot) = methods::cacheable_write_slot(obj, state, bytes, name as usize) {
                cache.publish_slot(state.class, epoch, slot, |slot| slot as i64);
            }
        }
    }
    result
}

/// Whether `obj.name(...)` can skip the separate attribute read, answered from
/// the method cache when possible (see `hydro_plain_method_receiver`).
///
/// # Safety
/// See [`site`] and [`name_bytes`].
#[inline]
pub(crate) unsafe fn plain_method_receiver(
    obj: i64,
    name: *const u8,
    len: usize,
    cache: *const SiteCache,
) -> bool {
    // SAFETY: forwarded from the caller.
    if let Some(site) = unsafe { site(cache) } {
        let hit = match value::as_instance(obj) {
            Some(state) => site.matches(state.class),
            None => site.native_builtin(obj),
        };
        if hit {
            return true;
        }
    }
    // SAFETY: forwarded from the caller.
    unsafe { name_bytes(name, len) }
        .is_some_and(|bytes| methods::plain_method_receiver_bytes(obj, bytes))
}

/// `obj.name(args...)`.
///
/// # Safety
/// See [`site`] and [`name_bytes`]; `argv` holds `argc` tagged values that the
/// caller keeps rooted for the call.
#[inline]
pub(crate) unsafe fn call_method(
    obj: i64,
    name: *const u8,
    len: usize,
    argc: usize,
    argv: *const i64,
    cache: *const SiteCache,
) -> i64 {
    // SAFETY: forwarded from the caller.
    let site = unsafe { site(cache) };
    if let Some(site) = site.filter(|site| site.native_builtin(obj)) {
        // SAFETY: forwarded from the caller.
        if let Some(result) = unsafe { site.call_native(obj, argc, argv) } {
            return result;
        }
    }
    if let (Some(site), Some(state)) = (site, value::as_instance(obj)) {
        // Profilers see calls of runtime methods only on the ordinary path.
        if site.matches(state.class) && !crate::abi::trace_line_active() {
            // SAFETY: forwarded from the caller.
            if let Some(result) = unsafe { site.call_native(obj, argc, argv) } {
                return result;
            }
            let shape = site.shape.load(Ordering::Relaxed);
            let arity = (shape & 0xffff_ffff) as usize;
            let entry = site.entry.load(Ordering::Relaxed);
            if (arity == argc + 1 || entry == 0)
                && match state.attrs.inline_shape_len() {
                    Some(shape_len) => shape_len == (shape >> 32) as usize,
                    // SAFETY: forwarded from the caller.
                    None => unsafe { name_bytes(name, len) }
                        .is_some_and(|bytes| state.attrs.generic_lacks(bytes)),
                }
            {
                if entry == 0 {
                    let args = if argc == 0 {
                        &[][..]
                    } else {
                        // SAFETY: `argv` holds `argc` readable values.
                        unsafe { std::slice::from_raw_parts(argv, argc) }
                    };
                    return methods::call_cached_bound(
                        site.payload.load(Ordering::Relaxed),
                        site.defining.load(Ordering::Relaxed),
                        obj,
                        args,
                    );
                }
                let direct = site.direct.load(Ordering::Relaxed);
                let mut buffer = [NONE; MAX_METHOD_ARGS];
                buffer[0] = obj;
                for (index, slot) in buffer[1..=argc].iter_mut().enumerate() {
                    // SAFETY: `argv` holds `argc` readable values.
                    *slot = unsafe { *argv.add(index) };
                }
                if direct != 0 {
                    return builtins::call_wrapper(direct, &buffer);
                }
                let defining = site.defining.load(Ordering::Relaxed);
                let _guard = methods::DefiningClassGuard::enter(defining);
                return builtins::call_generated_plain_entry(
                    site.payload.load(Ordering::Relaxed),
                    entry,
                    argc + 1,
                    buffer.as_ptr(),
                );
            }
        }
    }
    // SAFETY: forwarded from the caller.
    unsafe { call_method_miss(obj, name, len, argc, argv, cache) }
}

/// `await obj.name(args...)` when the site has cached a plain `async def`
/// method. `None` means that nothing ran and the ordinary call is needed.
///
/// # Safety
/// See [`call_method`].
pub(crate) unsafe fn await_method(
    obj: i64,
    name: *const u8,
    len: usize,
    argc: usize,
    argv: *const i64,
    cache: *const SiteCache,
) -> Option<i64> {
    // SAFETY: forwarded from the caller.
    let site = unsafe { site(cache) }?;
    let state = value::as_instance(obj)?;
    let shape = site.shape.load(Ordering::Relaxed);
    if !site.matches(state.class)
        || shape & NATIVE_SITE != 0
        || site.entry.load(Ordering::Relaxed) != 0
    {
        return None;
    }
    let unshadowed = match state.attrs.inline_shape_len() {
        Some(shape_len) => shape_len == (shape >> 32) as usize,
        // SAFETY: forwarded from the caller.
        None => {
            unsafe { name_bytes(name, len) }.is_some_and(|bytes| state.attrs.generic_lacks(bytes))
        }
    };
    if !unshadowed || (argc != 0 && argv.is_null()) {
        return None;
    }
    let args = if argc == 0 {
        &[][..]
    } else {
        // SAFETY: `argv` holds `argc` readable values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    crate::fiber::await_function(site.payload.load(Ordering::Relaxed), Some(obj), args)
}

#[inline(never)]
unsafe fn call_method_miss(
    obj: i64,
    name: *const u8,
    len: usize,
    argc: usize,
    argv: *const i64,
    cache: *const SiteCache,
) -> i64 {
    // The cache is filled before the call: the callee may run for the whole
    // program (an event loop), and later executions should already hit.
    // SAFETY: forwarded from the caller.
    if let (Some(cache), Some(bytes)) = (unsafe { site(cache) }, unsafe { name_bytes(name, len) }) {
        let epoch = value::class_epoch();
        if cache.may_fill() && cacheable_method_name(bytes) && (argc == 0 || !argv.is_null()) {
            if let Some((key, handler, min_args, max_args)) = native_fast::site_plan(obj, bytes) {
                if cache.accepts(key) {
                    let shape = NATIVE_SITE | u64::from(max_args) << 8 | u64::from(min_args);
                    cache.publish(key, epoch, 0, handler as usize, 0, shape, 0);
                }
                return methods::call(obj, name, len, argc, argv);
            }
        }
        if let Some(state) = value::as_instance(obj) {
            if cache.may_fill()
                && argc < MAX_METHOD_ARGS
                && (argc == 0 || !argv.is_null())
                && cacheable_method_name(bytes)
                && cache.accepts(state.class)
            {
                if let Some(plan) = methods::cacheable_method(obj, state, bytes, name as usize) {
                    if plan.arity == argc + 1 || plan.entry == 0 {
                        let shape = plan.arity as u64 | (plan.shape_len as u64) << 32;
                        cache.publish(
                            state.class,
                            epoch,
                            plan.function,
                            plan.entry,
                            plan.defining,
                            shape,
                            plan.direct,
                        );
                    }
                } else {
                    cache.changes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    methods::call(obj, name, len, argc, argv)
}
