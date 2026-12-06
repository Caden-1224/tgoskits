use alloc::{boxed::Box, sync::Arc};
use core::{
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use super::WaitQueue;
use crate::{
    runtime::{lock::PreemptTicketLock, task_runtime},
    thread::{TaskError, current::validate_blocking_context},
    time::MonotonicDeadline,
};

/// Which bits must be set for an event-group wait to succeed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventWaitMode {
    /// At least one requested bit.
    Any,
    /// Every requested bit.
    All,
}

impl EventWaitMode {
    fn matches(self, bits: u32, mask: u32) -> bool {
        match self {
            Self::Any => bits & mask != 0,
            Self::All => bits & mask == mask,
        }
    }
}

/// Why an event-group wait did not complete successfully.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EventGroupError {
    /// No event bits were requested.
    #[error("event-group wait mask is empty")]
    EmptyMask,
    /// The requested bits did not match before the timeout.
    #[error("event-group wait timed out")]
    Timeout,
    /// The runtime rejected the blocking operation.
    #[error(transparent)]
    Task(#[from] TaskError),
}

/// A shared 32-bit event bitmap for synchronization in task context.
///
/// A single [`Self::set`] evaluates all registered waiters against the same
/// snapshot, before clearing any bits. This is not an IRQ-safe primitive.
#[derive(Debug)]
pub struct EventGroup {
    state: PreemptTicketLock<State>,
}

type Waiters = Option<Box<Registration>>;

#[derive(Debug)]
struct State {
    bits: u32,
    waiters: Waiters,
}

#[derive(Debug)]
struct Registration {
    waiter: Arc<Waiter>,
    next: Waiters,
}

#[derive(Debug)]
struct Waiter {
    mask: u32,
    mode: EventWaitMode,
    clear: bool,
    deadline: Option<MonotonicDeadline>,
    ready: WaitQueue,
    snapshot: AtomicU32,
}

impl Waiter {
    fn snapshot(&self) -> Option<u32> {
        let bits = self.snapshot.load(Ordering::Acquire);
        // A successful nonempty wait always has at least one set bit.
        (bits != 0).then_some(bits)
    }
}

// Only the state lock owner may remove a registration. Move the detached node
// out of the critical section instead of running allocator code under the lock.
fn unlink(link: &mut Waiters) -> Box<Registration> {
    let mut node = link.take().expect("only occupied links are unlinked");
    *link = node.next.take();
    node
}

impl EventGroup {
    /// Creates an event group with the given initial bits.
    pub const fn new(initial: u32) -> Self {
        Self {
            state: PreemptTicketLock::new(State {
                bits: initial,
                waiters: None,
            }),
        }
    }

    /// Returns the currently retained event bits.
    ///
    /// # Panics
    ///
    /// Panics in hard IRQ context.
    pub fn bits(&self) -> u32 {
        assert!(
            !task_runtime::in_hard_irq(),
            "EventGroup is task-context-only"
        );
        self.state.lock().bits
    }

    /// Sets the requested bits and notifies newly satisfied waiters.
    ///
    /// # Panics
    ///
    /// Panics in hard IRQ context.
    pub fn set(&self, mask: u32) {
        assert!(
            !task_runtime::in_hard_irq(),
            "EventGroup is task-context-only"
        );
        let mut selected = None;
        let snapshot;
        {
            let mut state = self.state.lock();
            snapshot = state.bits | mask;
            let now = task_runtime::monotonic_now();
            let mut clear_mask = 0;
            let mut link = &mut state.waiters;
            while let Some(node) = link {
                let waiter = &node.waiter;
                if !waiter
                    .deadline
                    .is_some_and(|deadline| now.reached(deadline))
                    && waiter.mode.matches(snapshot, waiter.mask)
                {
                    if waiter.clear {
                        clear_mask |= waiter.mask;
                    }
                    let mut node = unlink(link);
                    node.next = selected.take();
                    selected = Some(node);
                } else {
                    // Borrow again after deciding so the unlink branch can
                    // modify the link itself rather than just its contents.
                    link = &mut link.as_mut().expect("link remains occupied").next;
                }
            }
            state.bits = snapshot & !clear_mask;
            // Publish all results under the same lock as the bit update. A
            // waiter timing out concurrently checks again under this lock.
            let mut next = selected.as_deref();
            while let Some(node) = next {
                node.waiter.snapshot.store(snapshot, Ordering::Release);
                next = node.next.as_deref();
            }
        }
        while let Some(mut node) = selected {
            selected = node.next.take();
            node.waiter.ready.notify_one();
        }
    }

    /// Waits for the requested bits and returns the complete pre-clear snapshot.
    ///
    /// If `clear` is true, the requested bits are cleared on success. A timeout
    /// never clears bits. `None` waits indefinitely; a zero duration checks
    /// the current bits once without parking. All calls, including a zero
    /// duration, require task context that permits blocking. Success committed
    /// before the deadline remains valid even if the waiter runs later.
    ///
    /// # Errors
    ///
    /// Returns [`EventGroupError::EmptyMask`] for a zero mask,
    /// [`EventGroupError::Timeout`] when no match wins before the timeout, or
    /// [`EventGroupError::Task`] when the caller cannot enter a blocking operation.
    pub fn wait(
        &self,
        mask: u32,
        mode: EventWaitMode,
        clear: bool,
        timeout: Option<Duration>,
    ) -> Result<u32, EventGroupError> {
        if mask == 0 {
            return Err(EventGroupError::EmptyMask);
        }
        validate_blocking_context()?;
        let poll = timeout == Some(Duration::ZERO);
        let deadline = timeout
            .filter(|_| !poll)
            .map(|duration| task_runtime::monotonic_now().deadline_after(duration));
        let mut registration: Waiters = None;
        let waiter = loop {
            let mut state = self.state.lock();
            if deadline.is_some_and(|deadline| task_runtime::monotonic_now().reached(deadline)) {
                return Err(EventGroupError::Timeout);
            }
            let snapshot = state.bits;
            if mode.matches(snapshot, mask) {
                if clear {
                    state.bits &= !mask;
                }
                return Ok(snapshot);
            }
            if poll {
                return Err(EventGroupError::Timeout);
            }
            if let Some(mut node) = registration.take() {
                let waiter = Arc::clone(&node.waiter);
                node.next = state.waiters.take();
                state.waiters = Some(node);
                break waiter;
            }
            drop(state);
            // Recheck the bits after allocating: a producer can set them
            // while the group is unlocked.
            registration = Some(Box::new(Registration {
                waiter: Arc::new(Waiter {
                    mask,
                    mode,
                    clear,
                    deadline,
                    ready: WaitQueue::new(),
                    snapshot: AtomicU32::new(0),
                }),
                next: None,
            }));
        };

        let mut lease = WaitLease {
            group: self,
            waiter: Some(&waiter),
        };
        let waited = waiter
            .ready
            .try_wait_until_inner(deadline, || waiter.snapshot().is_some());
        lease.unregister();
        // If set won while the runtime was rejecting or timing out the park,
        // its already committed snapshot wins over the park result.
        if let Some(snapshot) = waiter.snapshot() {
            return Ok(snapshot);
        }
        waited?;
        Err(EventGroupError::Timeout)
    }
}

struct WaitLease<'a> {
    group: &'a EventGroup,
    waiter: Option<&'a Arc<Waiter>>,
}

impl WaitLease<'_> {
    fn unregister(&mut self) {
        let Some(waiter) = self.waiter.take() else {
            return;
        };
        let mut state = self.group.state.lock();
        let mut link = &mut state.waiters;
        while let Some(node) = link {
            if Arc::ptr_eq(&node.waiter, waiter) {
                let removed = unlink(link);
                drop(state);
                drop(removed);
                return;
            }
            link = &mut link.as_mut().expect("link remains occupied").next;
        }
    }
}

impl Drop for WaitLease<'_> {
    fn drop(&mut self) {
        self.unregister();
    }
}
