//! A condition variable that knows whether anybody waits.
//!
//! `std`'s futex-based `Condvar` enters the kernel for every notification. The
//! runtime notifies on each `lock.release()`, `queue.put()` and blocking
//! operation, nearly always without a waiter, so [`WaitSignal`] counts them.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, LockResult, MutexGuard, WaitTimeoutResult};
use std::time::Duration;

/// Same contract as [`Condvar`]: a notifier must have changed the awaited state
/// while holding the mutex the waiters pass in. A waiter counts itself under
/// that mutex, so it either sees the new state or is seen by the notifier.
#[derive(Default)]
pub(crate) struct WaitSignal {
    condvar: Condvar,
    waiting: AtomicUsize,
}

impl WaitSignal {
    pub(crate) const fn new() -> WaitSignal {
        WaitSignal {
            condvar: Condvar::new(),
            waiting: AtomicUsize::new(0),
        }
    }

    pub(crate) fn wait<'a, T>(&self, guard: MutexGuard<'a, T>) -> LockResult<MutexGuard<'a, T>> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let result = self.condvar.wait(guard);
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        result
    }

    pub(crate) fn wait_timeout<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        limit: Duration,
    ) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let result = self.condvar.wait_timeout(guard, limit);
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        result
    }

    #[inline]
    pub(crate) fn notify_one(&self) {
        if self.waiting.load(Ordering::SeqCst) != 0 {
            self.condvar.notify_one();
        }
    }

    #[inline]
    pub(crate) fn notify_all(&self) {
        if self.waiting.load(Ordering::SeqCst) != 0 {
            self.condvar.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WaitSignal;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn no_wakeup_is_lost_between_threads() {
        let shared = Arc::new((Mutex::new(0u32), WaitSignal::new()));
        let other = shared.clone();
        let rounds = 20_000;
        let turn = move |shared: &(Mutex<u32>, WaitSignal), parity: u32| {
            for round in 0..rounds {
                let mut value = shared.0.lock().expect("lock");
                while *value % 2 != parity {
                    value = shared.1.wait(value).expect("wait");
                }
                assert_eq!(*value, round * 2 + parity);
                *value += 1;
                drop(value);
                shared.1.notify_one();
            }
        };
        let partner = std::thread::spawn(move || turn(&other, 1));
        turn(&shared, 0);
        partner.join().expect("partner");
        assert_eq!(*shared.0.lock().expect("lock"), rounds * 2);
        assert_eq!(shared.1.waiting.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_timed_out_waiter_no_longer_counts() {
        let (state, signal) = (Mutex::new(()), WaitSignal::new());
        let guard = state.lock().expect("lock");
        let (_guard, result) = signal
            .wait_timeout(guard, Duration::from_millis(1))
            .expect("wait");
        assert!(result.timed_out());
        assert_eq!(signal.waiting.load(Ordering::SeqCst), 0);
    }
}
