#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use crate::heap::WEAK_TEST_LOCK;
use crate::value::{as_class, as_instance, encode_int, str_alloc, FALSE, TRUE};

/// Counts callback invocations and records the reference argument.
static CALLBACK_CALLS: AtomicUsize = AtomicUsize::new(0);
static CALLBACK_LAST: AtomicI64 = AtomicI64::new(0);

/// A generated-wrapper-shaped callback: receives the reference as its
/// single positional argument.
unsafe extern "C" fn counting_callback(argv: *const i64) -> i64 {
    CALLBACK_CALLS.fetch_add(1, Ordering::SeqCst);
    if !argv.is_null() {
        // SAFETY: the caller passes one readable tagged argument.
        CALLBACK_LAST.store(unsafe { *argv }, Ordering::SeqCst);
    }
    NONE
}

fn counting_ref_callback() -> i64 {
    let entry: unsafe extern "C" fn(*const i64) -> i64 = counting_callback;
    value::function_new_with_flags(entry as usize, 1, "weakref_callback".to_string(), 0)
}

fn reset_callback_counter() {
    CALLBACK_CALLS.store(0, Ordering::SeqCst);
    CALLBACK_LAST.store(0, Ordering::SeqCst);
}

fn weak_guard() -> std::sync::MutexGuard<'static, ()> {
    let guard = WEAK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    crate::heap::weakref_tests_clear();
    reset_callback_counter();
    guard
}

fn new_instance(class: i64) -> i64 {
    value::instance_new(class)
}

fn target_instance(name: &str) -> i64 {
    let class = value::class_new(name.to_string(), NONE, Vec::new());
    new_instance(class)
}

fn new_reference(target: i64) -> i64 {
    let reference = new_instance(reference_class());
    let _ = reference_init(&[reference, target]);
    reference
}

#[test]
fn reference_resolves_a_live_target() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let reference = new_reference(target);
    assert!(!exc::pending());
    assert_eq!(reference_call(&[reference]), target);
    assert_eq!(getweakrefcount(&[target]), encode_int(1).unwrap());
    assert_eq!(as_instance(reference).unwrap().class, reference_class());
}

#[test]
fn references_to_the_same_target_compare_equal() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let other = target_instance("D");
    let first = new_reference(target);
    let second = new_reference(target);
    let different = new_reference(other);
    assert_eq!(reference_eq(&[first, second], false), TRUE);
    assert_eq!(reference_eq(&[first, different], false), FALSE);
    assert_eq!(reference_eq(&[first, different], true), TRUE);
}

#[test]
fn hash_matches_the_target() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let reference = new_reference(target);
    let expected = crate::builtins::hash(target);
    assert!(!exc::pending());
    assert_eq!(reference_hash(&[reference]), expected);
}

#[test]
fn invalid_target_raises_type_error() {
    let _guard = weak_guard();
    exc::init();
    let reference = new_instance(reference_class());
    let list = value::list_new(Vec::new());
    assert_eq!(reference_init(&[reference, list]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn non_callable_callback_raises_type_error() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let reference = new_instance(reference_class());
    let not_callable = encode_int(7).unwrap();
    assert_eq!(reference_init(&[reference, target, not_callable]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("callable"));
    exc::clear();
}

#[test]
fn callback_is_armed_and_visible() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let callback = counting_ref_callback();
    let reference = new_instance(reference_class());
    assert_eq!(reference_init(&[reference, target, callback]), NONE);
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(reference, "__callback__"),
        Some(callback)
    );
    assert_eq!(reference_call(&[reference]), target);
    // Merely arming a callback does not run it.
    assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 0);
}

#[test]
fn callback_runs_once_when_target_is_cleared() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let callback = counting_ref_callback();
    let reference = new_instance(reference_class());
    assert_eq!(reference_init(&[reference, target, callback]), NONE);
    assert!(!exc::pending());

    // Clearing the target arms the callback; it must not run inline.
    crate::heap::weakref_test_kill(reference);
    assert_eq!(reference_call(&[reference]), NONE);
    assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 0);

    crate::heap::run_pending_weakref_callbacks();
    assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(CALLBACK_LAST.load(Ordering::SeqCst), reference);
    assert!(!exc::pending());

    // Clearing/draining again must not invoke it a second time.
    crate::heap::weakref_test_kill(reference);
    crate::heap::run_pending_weakref_callbacks();
    assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 1);
    assert!(!exc::pending());
}

#[test]
fn raising_callback_is_reported_and_cleared() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    // `len(reference)` has no `__len__` and raises TypeError.
    let callback = value::builtin_function_new(hydro_ir::Builtin::Len);
    let reference = new_instance(reference_class());
    assert_eq!(reference_init(&[reference, target, callback]), NONE);
    assert!(!exc::pending());
    crate::heap::weakref_test_kill(reference);
    crate::heap::run_pending_weakref_callbacks();
    // The unraisable callback exception is reported and cleared; it must
    // not leak into the caller's exception state.
    assert!(!exc::pending());
}

#[test]
fn weakset_style_ref_with_closure_callback_is_accepted() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let callback = counting_ref_callback();
    // `_weakrefset` calls `ref(item, self._remove)`; a callable callback
    // must be accepted (no TypeError) and armed.
    let reference = module_ref(&[target, callback]);
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(reference, "__callback__"),
        Some(callback)
    );
    assert_eq!(reference_call(&[reference]), target);
}

#[test]
fn callable_proxy_accepts_and_runs_callback() {
    let _guard = weak_guard();
    exc::init();
    let call_body = value::native_function_new("_weakref", "_weakref_proxy_call", usize::MAX);
    let target_class = value::class_new(
        "Callable".to_string(),
        NONE,
        vec![("__call__".to_string(), call_body)],
    );
    let target = new_instance(target_class);
    let callback = counting_ref_callback();
    let proxy = module_proxy(&[target, callback]);
    assert!(!exc::pending());
    assert_eq!(value::instance_attr(proxy, "__callback__"), Some(callback));
    assert_eq!(reference_call(&[proxy]), target);

    crate::heap::weakref_test_kill(proxy);
    crate::heap::run_pending_weakref_callbacks();
    assert_eq!(CALLBACK_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(CALLBACK_LAST.load(Ordering::SeqCst), proxy);
    assert!(!exc::pending());
}

#[test]
fn non_callable_proxy_is_a_reference_proxy() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    // A non-callable target is supported: CPython returns a `ProxyType`
    // instance that forwards the object protocol rather than refusing the
    // proxy.
    let proxy = module_proxy(&[target]);
    assert!(!exc::pending());
    assert_eq!(as_instance(proxy).unwrap().class, proxy_class());
    assert_eq!(crate::heap::weakref_target(proxy), target);
}

#[test]
fn callable_proxy_resolves_and_calls() {
    let _guard = weak_guard();
    exc::init();
    // A target class with a call body; only its presence in the class
    // namespace matters for the proxy.
    let call_body = value::native_function_new("_weakref", "_weakref_proxy_call", usize::MAX);
    let target_class = value::class_new(
        "Callable".to_string(),
        NONE,
        vec![("__call__".to_string(), call_body)],
    );
    let target = new_instance(target_class);
    assert!(is_callable(target));
    let proxy = module_proxy(&[target]);
    assert!(!exc::pending());
    assert_eq!(as_instance(proxy).unwrap().class, callable_proxy_class());
    assert_eq!(reference_call(&[proxy]), target);
    assert!(as_class(proxy_class()).is_some());
}

#[test]
fn getweakrefs_lists_registered_references() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let first = new_reference(target);
    let second = new_reference(target);
    let list = getweakrefs(&[target]);
    assert!(!exc::pending());
    let items = value::as_list(list).expect("list result");
    assert_eq!(items.len(), 2);
    assert!(items.contains(&first));
    assert!(items.contains(&second));
    // The refs are pinned only while the call builds its list.
    assert!(crate::heap::weakref_target_raw(first).is_some());
}

#[test]
fn getweakrefs_skips_cleared_references() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let live = new_reference(target);
    let dead = new_reference(target);
    crate::heap::weakref_test_kill(dead);
    let list = getweakrefs(&[target]);
    assert!(!exc::pending());
    let items = value::as_list(list).expect("list result");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0], live);
}

#[test]
fn remove_dead_weakref_deletes_only_dead_entries() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let live = new_reference(target);
    let dead = new_reference(target);
    crate::heap::weakref_test_kill(dead);
    let live_key = str_alloc("live".to_string());
    let dead_key = str_alloc("dead".to_string());
    let mapping = value::dict_new(vec![(live_key, live), (dead_key, dead)]);
    let _ = remove_dead_weakref(&[mapping, dead_key]);
    assert!(!exc::pending());
    let pairs = value::as_dict(mapping).expect("dict");
    assert_eq!(pairs.len(), 1);
    assert_eq!(value::as_str(pairs[0].0), Some("live"));
    // Removing the live entry is a no-op.
    let _ = remove_dead_weakref(&[mapping, live_key]);
    assert_eq!(value::as_dict(mapping).map(|pairs| pairs.len()), Some(1));
    assert!(!exc::pending());
}

#[test]
fn dead_reference_hash_and_equality() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let first = new_reference(target);
    let second = new_reference(target);
    crate::heap::weakref_test_kill(first);
    crate::heap::weakref_test_kill(second);
    // Dead references compare by identity.
    assert_eq!(reference_eq(&[first, first], false), TRUE);
    assert_eq!(reference_eq(&[first, second], false), FALSE);
    assert_eq!(reference_call(&[first]), NONE);
    // A reference that was never hashed while its target was alive cannot be
    // hashed once the target is gone (CPython raises TypeError).
    assert_eq!(reference_hash(&[first]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn hash_is_cached_when_the_target_dies() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let hashed = new_reference(target);
    // `never_hashed` is deliberately not hashed while the target is alive.
    let never_hashed = new_reference(target);
    let alive = reference_hash(&[hashed]);
    assert!(!exc::pending());

    crate::heap::weakref_test_kill(hashed);
    crate::heap::weakref_test_kill(never_hashed);

    // The cached hash survives the target's death and is not recomputed.
    assert_eq!(reference_hash(&[hashed]), alive);
    assert!(!exc::pending());
    // A reference never hashed while alive still raises.
    assert_eq!(reference_hash(&[never_hashed]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn dead_reference_key_can_be_deleted_from_a_mapping() {
    let _guard = weak_guard();
    exc::init();
    // `WeakKeyDictionary.__setitem__` stores `ref(key, self._remove)` as a
    // dict key; its `_remove` callback receives the dead reference and does
    // `del self.data[ref]`. That deletion needs the reference's cached hash,
    // exactly like this dict round trip.
    let target = target_instance("C");
    let reference = new_reference(target);
    let mapping = value::dict_new(vec![(reference, TRUE)]);
    crate::heap::weakref_test_kill(reference);

    let mut pairs = value::dict_pairs_mut(mapping).expect("mapping");
    let removed = pairs.remove(reference);
    assert!(removed.is_some());
    assert!(!exc::pending());
    assert_eq!(value::as_dict(mapping).map(|pairs| pairs.len()), Some(0));
}

#[test]
fn repr_reports_live_and_dead_references() {
    let _guard = weak_guard();
    exc::init();
    let target = target_instance("C");
    let reference = new_reference(target);
    let live = reference_repr(&[reference]);
    assert!(value::as_str(live).unwrap().contains("weakref to"));
    crate::heap::weakref_tests_clear();
    let uninitialized = reference_repr(&[reference]);
    assert_eq!(
        value::as_str(uninitialized),
        Some("<weakref uninitialized>")
    );
}
