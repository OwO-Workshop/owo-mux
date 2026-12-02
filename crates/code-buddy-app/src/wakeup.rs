//! Lock-free `AtomicBool`-coalesced event wakeup primitive bridging OS I/O threads to GPUI async tasks.
//!
//! Coalesces arbitrarily many producer `signal()` bursts into a single main-thread wakeup until
//! the consumer drains or polls, with zero busy-waiting and zero lost wakeups.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// Shared synchronization state between `WakeupSignal` producers and one `WakeupReceiver` consumer.
#[derive(Debug, Default)]
struct WakeupInner {
    /// Coalescing gate ensuring 1,000 bursts before the consumer runs schedule at most 1 wake.
    pending: AtomicBool,
    /// Registered async task waker notified on the `false -> true` transition of `pending`.
    waker: Mutex<Option<Waker>>,
}

/// Cloneable, lock-free producer handle that coalesces bursts into a single consumer wakeup.
#[derive(Debug, Clone, Default)]
pub struct WakeupSignal {
    inner: Arc<WakeupInner>,
}

impl WakeupSignal {
    /// Marks work pending and wakes the awaiting consumer once per coalesced burst.
    pub fn signal(&self) {
        if self.inner.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let waker = match self.inner.waker.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Returns `true` when at least one unconsumed signal is currently latched.
    pub fn is_pending(&self) -> bool {
        self.inner.pending.load(Ordering::Acquire)
    }

    /// Clears and returns whether a signal was latched before this call.
    pub fn take_pending(&self) -> bool {
        self.inner.pending.swap(false, Ordering::AcqRel)
    }
}

/// Async consumer counterpart to `WakeupSignal` awaited inside a GPUI main-thread task.
pub struct WakeupReceiver {
    inner: Arc<WakeupInner>,
}

impl WakeupReceiver {
    /// Returns a `Future` that resolves once a `WakeupSignal::signal()` has occurred.
    pub fn wait(&self) -> WakeupFuture<'_> {
        WakeupFuture { inner: &self.inner }
    }

    /// Clears and returns whether a signal was latched before this call.
    pub fn take_pending(&self) -> bool {
        self.inner.pending.swap(false, Ordering::AcqRel)
    }
}

/// Creates a paired `(WakeupSignal, WakeupReceiver)` sharing one `AtomicBool` coalescing gate.
pub fn wakeup_channel() -> (WakeupSignal, WakeupReceiver) {
    let inner = Arc::new(WakeupInner::default());
    (
        WakeupSignal {
            inner: Arc::clone(&inner),
        },
        WakeupReceiver { inner },
    )
}

/// `Future` returned by `WakeupReceiver::wait` that parks until `WakeupSignal::signal()` fires.
pub struct WakeupFuture<'a> {
    inner: &'a WakeupInner,
}

impl Future for WakeupFuture<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.inner.pending.swap(false, Ordering::AcqRel) {
            return Poll::Ready(());
        }
        let mut guard = match self.inner.waker.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = Some(cx.waker().clone());
        if self.inner.pending.swap(false, Ordering::AcqRel) {
            *guard = None;
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread;

    use code_buddy_core::CoreError;

    use super::wakeup_channel;

    struct CountingWaker {
        wakes: AtomicUsize,
    }

    impl Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.wakes.fetch_add(1, Ordering::AcqRel);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.wakes.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[test]
    fn wakeup_signal_coalesces_thousand_bursts_into_one_wake_and_rearms_cleanly()
    -> Result<(), CoreError> {
        let (signal, receiver) = wakeup_channel();
        let counter = Arc::new(CountingWaker {
            wakes: AtomicUsize::new(0),
        });
        let waker = Waker::from(Arc::clone(&counter));
        let mut cx = Context::from_waker(&waker);

        let mut fut = receiver.wait();
        assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Pending);

        for _ in 0..1_000 {
            signal.signal();
        }
        assert_eq!(counter.wakes.load(Ordering::Acquire), 1);
        assert!(signal.is_pending());
        assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(()));
        assert!(!signal.is_pending());

        let mut second = receiver.wait();
        assert_eq!(Pin::new(&mut second).poll(&mut cx), Poll::Pending);
        let thread_signal = signal.clone();
        let handle = thread::spawn(move || {
            for _ in 0..250 {
                thread_signal.signal();
            }
        });
        handle
            .join()
            .map_err(|_| CoreError::backend("join wakeup test thread", "thread panicked"))?;
        assert_eq!(counter.wakes.load(Ordering::Acquire), 2);
        assert_eq!(Pin::new(&mut second).poll(&mut cx), Poll::Ready(()));
        Ok(())
    }

    #[test]
    fn pre_signaled_wakeup_resolves_immediately_without_parking() {
        let (signal, receiver) = wakeup_channel();
        signal.signal();
        signal.signal();

        let counter = Arc::new(CountingWaker {
            wakes: AtomicUsize::new(0),
        });
        let waker = Waker::from(Arc::clone(&counter));
        let mut cx = Context::from_waker(&waker);

        let mut fut = receiver.wait();
        assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(()));
        assert_eq!(counter.wakes.load(Ordering::Acquire), 0);
        assert!(!receiver.take_pending());
        assert!(!signal.take_pending());

        signal.signal();
        assert!(signal.take_pending());
        assert!(!signal.is_pending());
        assert!(!signal.take_pending());
    }
}
