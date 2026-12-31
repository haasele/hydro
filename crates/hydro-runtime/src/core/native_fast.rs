//! Thread-local direct-mapped caches for native method fast paths.
//!
//! Dynamic calls on plain native builtins (`list.append`, `dict.get`,
//! `str.upper`/`str.lower`/`str` searches, `bytearray.extend`) and exact
//! `io.BytesIO`/`io.StringIO` instances resolve to a small handler table. The
//! handler runs directly from [`lookup_plan`] / [`predicate_or_compute`],
//! skipping the generic dispatcher's name decode, receiver-kind cascade and
//! method-name string matching on cache hits.
//!
//! Entries are validated by heap generation (a fresh program run invalidates
//! every slot), class epoch for instance receivers (class namespace mutations
//! invalidate cached native entries), the exact raw name pointer and a copy of
//! its bytes, and a receiver key derived from value representation and heap
//! kind (instances use their class value). Correctness never relies on the
//! name pointer alone: a slot only matches when the copied bytes are identical.

use std::cell::UnsafeCell;

use crate::value;

/// Largest raw method name cached inline; longer names bypass the caches.
pub(crate) const MAX_NAME: usize = 32;

/// Native fast method handler: `Some(result)` completes the call; `None`
/// falls back to the generic dispatcher for exact CPython diagnostics.
pub(crate) type NativeFastHandler = fn(i64, &[i64]) -> Option<i64>;

const PLAN_SLOTS: usize = 256;
const PREDICATE_SLOTS: usize = 256;

const DOMAIN_IMMEDIATE: u8 = 0;
const DOMAIN_HEAP: u8 = 1;
const DOMAIN_INSTANCE: u8 = 2;

#[derive(Clone, Copy)]
struct ReceiverKey {
    domain: u8,
    value: u64,
}

/// Receiver identity for cache validation. Immediates and specials are keyed
/// by their full tagged bit pattern; heap non-instances by their checked
/// header kind (the predicate cache additionally keys `KIND_FILE` text vs
/// binary mode); instances by their class value. Invalid tagged values bypass
/// the caches.
#[inline]
fn receiver_key(obj: i64) -> Option<ReceiverKey> {
    if value::is_heap(obj) {
        // SAFETY: heap tag checked; the receiver is a live runtime value.
        let header = unsafe { value::as_obj(obj) }?;
        if header.kind == value::KIND_INSTANCE {
            let state = value::as_instance(obj)?;
            return Some(ReceiverKey {
                domain: DOMAIN_INSTANCE,
                value: state.class as u64,
            });
        }
        return Some(ReceiverKey {
            domain: DOMAIN_HEAP,
            value: header.kind as u64,
        });
    }
    if value::is_int(obj) || value::is_special(obj) {
        return Some(ReceiverKey {
            domain: DOMAIN_IMMEDIATE,
            value: obj as u64,
        });
    }
    None
}

/// Receiver key for the predicate cache: like [`receiver_key`] but also
/// distinguishes text and binary `KIND_FILE` receivers, whose method surfaces
/// differ (`readall`/`readinto`/`read1`).
#[inline]
fn predicate_key(obj: i64) -> Option<ReceiverKey> {
    let mut key = receiver_key(obj)?;
    if key.domain == DOMAIN_HEAP
        && (key.value & 0xffff_ffff) == value::KIND_FILE as u64
        && value::as_file(obj).is_some_and(|file| file.binary())
    {
        key.value |= 1 << 32;
    }
    Some(key)
}

#[inline(always)]
fn slot_index(name_ptr: usize, key: ReceiverKey, slots: usize) -> usize {
    let mut hash = (name_ptr as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ key.value.wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ ((key.domain as u64) << 53);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^= hash >> 32;
    (hash as usize) & (slots - 1)
}

/// Compares a cached inline name against raw ABI bytes without an
/// out-of-line `bcmp` call for the common short identifiers.
#[inline(always)]
fn name_matches(stored: &[u8; MAX_NAME], stored_len: u8, bytes: &[u8]) -> bool {
    let len = bytes.len();
    if usize::from(stored_len) != len {
        return false;
    }
    match len {
        0 => true,
        1 => stored[0] == bytes[0],
        2 => stored[0..2] == bytes[0..2],
        3 => stored[0..3] == bytes[0..3],
        4 => stored[0..4] == bytes[0..4],
        5 => stored[0..5] == bytes[0..5],
        6 => stored[0..6] == bytes[0..6],
        7 => stored[0..7] == bytes[0..7],
        8 => stored[0..8] == bytes[0..8],
        _ => &stored[..len] == bytes,
    }
}

#[derive(Clone, Copy)]
struct PlanSlot {
    generation: u64,
    epoch: u64,
    name_ptr: usize,
    key_value: u64,
    key_domain: u8,
    name_len: u8,
    valid: bool,
    min_args: u8,
    max_args: u8,
    name_bytes: [u8; MAX_NAME],
    handler: NativeFastHandler,
}

fn no_plan(_obj: i64, _args: &[i64]) -> Option<i64> {
    None
}

const EMPTY_PLAN_SLOT: PlanSlot = PlanSlot {
    generation: 0,
    epoch: 0,
    name_ptr: 0,
    key_value: 0,
    key_domain: 0,
    name_len: 0,
    valid: false,
    min_args: 0,
    max_args: 0,
    name_bytes: [0; MAX_NAME],
    handler: no_plan,
};

#[derive(Clone, Copy)]
struct PredicateSlot {
    generation: u64,
    epoch: u64,
    name_ptr: usize,
    key_value: u64,
    key_domain: u8,
    name_len: u8,
    valid: bool,
    answer: bool,
    name_bytes: [u8; MAX_NAME],
}

const EMPTY_PREDICATE_SLOT: PredicateSlot = PredicateSlot {
    generation: 0,
    epoch: 0,
    name_ptr: 0,
    key_value: 0,
    key_domain: 0,
    name_len: 0,
    valid: false,
    answer: false,
    name_bytes: [0; MAX_NAME],
};

thread_local! {
    static PLAN_CACHE: UnsafeCell<[PlanSlot; PLAN_SLOTS]> =
        const { UnsafeCell::new([EMPTY_PLAN_SLOT; PLAN_SLOTS]) };
    static PREDICATE_CACHE: UnsafeCell<[PredicateSlot; PREDICATE_SLOTS]> =
        const { UnsafeCell::new([EMPTY_PREDICATE_SLOT; PREDICATE_SLOTS]) };
}

/// Resolves the fast handler for a non-instance plain builtin or exact memio
/// instance. Only methods with exact fast handlers are returned.
fn resolve_plan(obj: i64, key: ReceiverKey, bytes: &[u8]) -> Option<(NativeFastHandler, u8, u8)> {
    match key.domain {
        DOMAIN_INSTANCE => {
            let (handler, min_args, max_args) = crate::modules::io::memio_fast_lookup(obj, bytes)?;
            Some((handler, min_args, max_args))
        }
        DOMAIN_HEAP => {
            let kind = (key.value & 0xffff_ffff) as u32;
            match kind {
                value::KIND_LIST => match bytes {
                    b"append" => Some((
                        crate::core::methods::native_list_append as NativeFastHandler,
                        1,
                        1,
                    )),
                    _ => None,
                },
                value::KIND_DICT => match bytes {
                    b"get" => Some((
                        crate::core::methods::native_dict_get as NativeFastHandler,
                        1,
                        2,
                    )),
                    _ => None,
                },
                value::KIND_STR => match bytes {
                    b"upper" => Some((
                        crate::core::methods::native_str_upper as NativeFastHandler,
                        0,
                        0,
                    )),
                    b"lower" => Some((
                        crate::core::methods::native_str_lower as NativeFastHandler,
                        0,
                        0,
                    )),
                    b"capitalize" => Some((
                        crate::core::methods::native_str_capitalize as NativeFastHandler,
                        0,
                        0,
                    )),
                    b"split" => Some((
                        crate::core::methods::native_str_split as NativeFastHandler,
                        0,
                        2,
                    )),
                    b"strip" => Some((
                        crate::core::methods::native_str_strip as NativeFastHandler,
                        0,
                        1,
                    )),
                    b"lstrip" => Some((
                        crate::core::methods::native_str_lstrip as NativeFastHandler,
                        0,
                        1,
                    )),
                    b"rstrip" => Some((
                        crate::core::methods::native_str_rstrip as NativeFastHandler,
                        0,
                        1,
                    )),
                    b"replace" => Some((
                        crate::core::methods::native_str_replace as NativeFastHandler,
                        2,
                        2,
                    )),
                    b"encode" => Some((
                        crate::core::methods::native_str_encode as NativeFastHandler,
                        0,
                        2,
                    )),
                    _ => crate::core::methods::native_str_search_plan(bytes),
                },
                value::KIND_BYTES => match bytes {
                    b"decode" => Some((
                        crate::core::methods::native_bytes_decode as NativeFastHandler,
                        0,
                        2,
                    )),
                    _ => None,
                },
                value::KIND_LOCK => crate::core::methods::native_lock_plan(bytes),
                value::KIND_BYTEARRAY => match bytes {
                    b"extend" => Some((
                        crate::core::methods::native_bytearray_extend as NativeFastHandler,
                        1,
                        1,
                    )),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

/// Cache key and fast handler a call site may keep for `obj.<bytes>(...)`.
///
/// A builtin receiver is keyed by its kind, whose method table is immutable,
/// as a negative number that no class value can equal. An instance is keyed by
/// its class and additionally valid only for the current class epoch.
pub(crate) fn site_plan(obj: i64, bytes: &[u8]) -> Option<(i64, NativeFastHandler, u8, u8)> {
    if let Some(state) = value::as_instance(obj) {
        let (handler, min_args, max_args) = crate::modules::io::memio_fast_lookup(obj, bytes)
            .or_else(|| crate::modules::collections::deque_native_plan(state, bytes))?;
        return Some((state.class, handler, min_args, max_args));
    }
    let key = site_kind_key(obj)?;
    if value::as_random(obj).is_some() {
        let (handler, min_args, max_args) = crate::modules::random::native_plan(bytes)?;
        return Some((key, handler, min_args, max_args));
    }
    if !value::is_plain_builtin(obj) && value::as_lock(obj).is_none() {
        return None;
    }
    let (handler, min_args, max_args) = resolve_plan(obj, receiver_key(obj)?, bytes)?;
    Some((key, handler, min_args, max_args))
}

/// The [`site_plan`] key of a heap value that is not a class instance.
#[inline(always)]
pub(crate) fn site_kind_key(obj: i64) -> Option<i64> {
    if !value::is_heap(obj) {
        return None;
    }
    // SAFETY: heap tag checked; the receiver is a live runtime value.
    let header = unsafe { value::as_obj(obj) }?;
    Some(i64::MIN | i64::from(header.kind))
}

/// Looks up (or resolves and caches) a fast plan for `obj.<bytes>`.
#[inline]
pub(crate) fn lookup_plan(
    obj: i64,
    bytes: &[u8],
    raw_name_ptr: usize,
) -> Option<(NativeFastHandler, u8, u8)> {
    let len = bytes.len();
    if len == 0 || len > MAX_NAME {
        return None;
    }
    let key = receiver_key(obj)?;
    if key.domain == DOMAIN_IMMEDIATE {
        return None;
    }
    if key.domain == DOMAIN_HEAP {
        let kind = (key.value & 0xffff_ffff) as u32;
        if !matches!(
            kind,
            value::KIND_LIST
                | value::KIND_DICT
                | value::KIND_STR
                | value::KIND_BYTES
                | value::KIND_BYTEARRAY
        ) {
            return None;
        }
    }
    let generation = crate::heap::generation();
    let epoch = if key.domain == DOMAIN_INSTANCE {
        value::class_epoch()
    } else {
        0
    };
    let index = slot_index(raw_name_ptr, key, PLAN_SLOTS);
    let hit = PLAN_CACHE.with(|cache| unsafe {
        // SAFETY: single-threaded thread-local slot array; read before any
        // user code runs and without retaining a reference afterwards.
        let slot = &(*cache.get())[index];
        if slot.valid
            && slot.generation == generation
            && (slot.key_domain != DOMAIN_INSTANCE || slot.epoch == epoch)
            && slot.name_ptr == raw_name_ptr
            && slot.key_domain == key.domain
            && slot.key_value == key.value
            && name_matches(&slot.name_bytes, slot.name_len, bytes)
        {
            Some((slot.handler, slot.min_args, slot.max_args))
        } else {
            None
        }
    });
    if hit.is_some() {
        return hit;
    }
    let (handler, min_args, max_args) = resolve_plan(obj, key, bytes)?;
    if crate::heap::generation() == generation
        && (key.domain != DOMAIN_INSTANCE || value::class_epoch() == epoch)
    {
        let mut slot = EMPTY_PLAN_SLOT;
        slot.generation = generation;
        slot.epoch = epoch;
        slot.name_ptr = raw_name_ptr;
        slot.key_value = key.value;
        slot.key_domain = key.domain;
        slot.name_len = len as u8;
        slot.valid = true;
        slot.min_args = min_args;
        slot.max_args = max_args;
        slot.name_bytes[..len].copy_from_slice(bytes);
        slot.handler = handler;
        PLAN_CACHE.with(|cache| unsafe {
            // SAFETY: single-threaded thread-local slot array; no user code
            // runs between building the slot and storing it.
            (*cache.get())[index] = slot;
        });
    }
    Some((handler, min_args, max_args))
}

#[inline]
fn predicate_slot_lookup(
    key: ReceiverKey,
    name_ptr: usize,
    generation: u64,
    epoch: u64,
    bytes: &[u8],
) -> Option<bool> {
    let index = slot_index(name_ptr, key, PREDICATE_SLOTS);
    PREDICATE_CACHE.with(|cache| unsafe {
        // SAFETY: single-threaded thread-local slot array; read before any
        // user code runs and without retaining a reference afterwards.
        let slot = &(*cache.get())[index];
        if slot.valid
            && slot.generation == generation
            && (slot.key_domain != DOMAIN_INSTANCE || slot.epoch == epoch)
            && slot.name_ptr == name_ptr
            && slot.key_domain == key.domain
            && slot.key_value == key.value
            && name_matches(&slot.name_bytes, slot.name_len, bytes)
        {
            Some(slot.answer)
        } else {
            None
        }
    })
}

#[inline]
fn predicate_slot_store(
    key: ReceiverKey,
    name_ptr: usize,
    generation: u64,
    epoch: u64,
    bytes: &[u8],
    answer: bool,
) {
    let len = bytes.len();
    let index = slot_index(name_ptr, key, PREDICATE_SLOTS);
    let mut slot = EMPTY_PREDICATE_SLOT;
    slot.generation = generation;
    slot.epoch = epoch;
    slot.name_ptr = name_ptr;
    slot.key_value = key.value;
    slot.key_domain = key.domain;
    slot.name_len = len as u8;
    slot.valid = true;
    slot.answer = answer;
    slot.name_bytes[..len].copy_from_slice(bytes);
    PREDICATE_CACHE.with(|cache| unsafe {
        // SAFETY: single-threaded thread-local slot array; no user code runs
        // between building the slot and storing it.
        (*cache.get())[index] = slot;
    });
}

/// Fast predicate-cache probe used by instance receivers that carry reserved
/// attributes (memory-io/deque state, builtin subclass payloads). A hit skips
/// the payload probes, plain-class lookup and method-name decoding.
#[inline]
pub(crate) fn predicate_lookup(obj: i64, bytes: &[u8]) -> Option<bool> {
    let len = bytes.len();
    if len == 0 || len > MAX_NAME {
        return None;
    }
    // Plain builtins are keyed by their kind; specials/immediates include the
    // full tagged value so `True`/`False`, `None` and other specials never
    // share an answer slot.
    let key = predicate_key(obj)?;
    let name_ptr = bytes.as_ptr() as usize;
    let generation = crate::heap::generation();
    let epoch = if key.domain == DOMAIN_INSTANCE {
        value::class_epoch()
    } else {
        0
    };
    predicate_slot_lookup(key, name_ptr, generation, epoch, bytes)
}

/// Answers (or caches) a [`crate::core::methods::plain_method_receiver_bytes`]
/// predicate from the fast thread-local cache. The compute closure only runs
/// on a miss and must not call back into this cache.
#[inline]
pub(crate) fn predicate_or_compute<F: FnOnce() -> bool>(
    obj: i64,
    bytes: &[u8],
    compute: F,
) -> bool {
    predicate_answer(obj, bytes, compute, true)
}

/// Like [`predicate_or_compute`], but caches only `true` answers. Used for
/// tail-only fallbacks where a cached negative could race a plain-class cache
/// revalidation for a user-defined class.
#[inline]
pub(crate) fn predicate_tail_or_compute<F: FnOnce() -> bool>(
    obj: i64,
    bytes: &[u8],
    compute: F,
) -> bool {
    predicate_answer(obj, bytes, compute, false)
}

#[inline]
fn predicate_answer<F: FnOnce() -> bool>(
    obj: i64,
    bytes: &[u8],
    compute: F,
    store_false: bool,
) -> bool {
    let len = bytes.len();
    if len == 0 || len > MAX_NAME {
        return compute();
    }
    let Some(key) = predicate_key(obj) else {
        return compute();
    };
    let name_ptr = bytes.as_ptr() as usize;
    let generation = crate::heap::generation();
    let epoch = if key.domain == DOMAIN_INSTANCE {
        value::class_epoch()
    } else {
        0
    };
    if let Some(answer) = predicate_slot_lookup(key, name_ptr, generation, epoch, bytes) {
        return answer;
    }
    let answer = compute();
    if (answer || store_false)
        && crate::heap::generation() == generation
        && (key.domain != DOMAIN_INSTANCE || value::class_epoch() == epoch)
    {
        predicate_slot_store(key, name_ptr, generation, epoch, bytes, answer);
    }
    answer
}
