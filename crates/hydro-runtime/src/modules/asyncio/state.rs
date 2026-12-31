//! Native state of futures and tasks.
//!
//! It lives in the native fields of the instance
//! ([`value::class_reserve_native_fields`]), so reading or writing one is a
//! single load or store. Python code cannot see the fields; the collector
//! traces them.

use crate::value;

/// One native field. A field that was never set reads as `None`.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(super) enum Field {
    /// `FUTURE_PENDING`, `FUTURE_CANCELLED` or `FUTURE_FINISHED`.
    State,
    Result,
    Exception,
    ExceptionTb,
    Loop,
    /// List of `(callback, context)` pairs, used from the second callback on.
    Callbacks,
    /// The only callback and its context, while there is just one: that case
    /// needs no list.
    CallbackFn,
    CallbackCtx,
    SourceTb,
    CancelMsg,
    CancelledExc,
    LogTb,
    Blocking,
    AwaitedBy,
    /// The task that is woken directly when the future is done.
    TaskWaiter,
    // Fields of a task.
    MustCancel,
    LogDestroyPending,
    NumCancels,
    /// The future the task waits for.
    FutWaiter,
    Coro,
    Name,
    Context,
    /// Cached bound method that resumes the task.
    Callback,
    /// Reusable loop handle of the task's next step.
    StepHandle,
    /// The future a `FutureIter` iterates, or `NONE` once it is closed.
    IterFuture,
}

// The last native field belongs to `collections.deque`.
const _: () = assert!((Field::IterFuture as usize) < value::NATIVE_FIELD_COUNT - 1);

#[inline]
pub(super) fn get(obj: i64, field: Field) -> Option<i64> {
    value::native_field(obj, field as usize)
}

#[inline]
pub(super) fn get_all<const N: usize>(obj: i64, fields: &[Field; N], out: &mut [Option<i64>; N]) {
    *out = fields.map(|field| get(obj, field));
}

#[inline]
pub(super) fn set(obj: i64, field: Field, item: i64) {
    value::set_native_field(obj, field as usize, item);
}

#[inline]
pub(super) fn set_all(obj: i64, items: &[(Field, i64)]) {
    for &(field, item) in items {
        set(obj, field, item);
    }
}

#[inline]
pub(super) fn remove(obj: i64, field: Field) {
    value::clear_native_field(obj, field as usize);
}
