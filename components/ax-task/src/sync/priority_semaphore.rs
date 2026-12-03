//! Counting semaphores whose waiters are granted in scheduling-priority order.

use alloc::sync::Arc;
use core::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use super::{
    RawSpinLock, WakePolicy,
    priority_order::{OrderedWaiters, priority_from_policy},
};
use crate::{
    runtime::{lock::PreemptScope, task_runtime},
    thread::{
        TaskError, ThreadWakeHandle,
        current::{self, CurrentParkStart},
    },
    time::MonotonicDeadline,
};

/// A counting semaphore that grants permits to the highest-priority waiter first.
///
/// `try_down` is IRQ-safe. `up` and the blocking operations are task-context
/// only because they wake queued task waiters; use [`crate::sync::Semaphore`]
/// for IRQ producers. A released permit is handed directly to the selected
/// waiter, so a new caller cannot steal it.
pub struct PrioritySemaphore {
    policy: WakePolicy,
    state: RawSpinLock<PrioritySemaphoreState>,
}

struct PrioritySemaphoreState {
    permits: usize,
    waiters: OrderedWaiters<Arc<PrioritySemaphoreWaiter>>,
}

struct PrioritySemaphoreWaiter {
    wake: ThreadWakeHandle,
    granted: AtomicBool,
    handoff_complete: AtomicBool,
    /// Absolute deadline this waiter was parked with, if any. Grant selection
    /// reads it so a permit is never handed to an already elapsed wait.
    deadline: Option<MonotonicDeadline>,
}

/// Failure to acquire or release a [`PrioritySemaphore`].
#[derive(Debug, thiserror::Error)]
pub enum PrioritySemaphoreError {
    /// The absolute deadline expired before a grant.
    #[error("priority semaphore wait timed out")]
    TimedOut,
    /// The available permit count cannot be incremented.
    #[error("priority semaphore permit count overflow")]
    CountOverflow,
    /// The scheduler rejected the caller's context or park transaction.
    #[error(transparent)]
    Task(#[from] TaskError),
}

struct PrioritySemaphoreRegistration<'a> {
    semaphore: &'a PrioritySemaphore,
    waiter: Arc<PrioritySemaphoreWaiter>,
    sequence: u64,
    permit_consumed: bool,
}

impl PrioritySemaphore {
    /// Creates a priority-ordered semaphore with `permits` initially available grants.
    pub const fn new(permits: usize) -> Self {
        Self::with_policy(permits, WakePolicy::Priority)
    }

    /// Creates a semaphore with an explicit wake policy.
    pub const fn with_policy(permits: usize, policy: WakePolicy) -> Self {
        Self {
            policy,
            state: RawSpinLock::new(PrioritySemaphoreState {
                permits,
                waiters: OrderedWaiters::new(),
            }),
        }
    }

    /// Returns this semaphore's wake policy.
    pub const fn policy(&self) -> WakePolicy {
        self.policy
    }

    /// Consumes one available permit without blocking, including in IRQ context.
    pub fn try_down(&self) -> bool {
        let mut state = self.state.lock_irqsave();
        if state.permits == 0 {
            return false;
        }
        state.permits -= 1;
        true
    }

    /// Waits without interruption until one permit is granted.
    ///
    /// # Errors
    ///
    /// Returns [`PrioritySemaphoreError::Task`] when the caller cannot block
    /// in its current scheduler context.
    pub fn down(&self) -> Result<(), PrioritySemaphoreError> {
        self.acquire(None)
    }

    /// Waits for a permit until an absolute monotonic deadline.
    ///
    /// # Errors
    ///
    /// Returns [`PrioritySemaphoreError::TimedOut`] when the deadline expires
    /// first, or [`PrioritySemaphoreError::Task`] when the caller cannot block.
    pub fn down_until(&self, deadline: MonotonicDeadline) -> Result<(), PrioritySemaphoreError> {
        self.acquire(Some(deadline))
    }

    /// Waits for a permit until the relative `timeout` elapses.
    ///
    /// # Errors
    ///
    /// Returns [`PrioritySemaphoreError::TimedOut`] when `timeout` expires
    /// first, or [`PrioritySemaphoreError::Task`] when the caller cannot block.
    pub fn down_timeout(&self, timeout: Duration) -> Result<(), PrioritySemaphoreError> {
        self.down_until(task_runtime::monotonic_now().deadline_after(timeout))
    }

    /// Releases a permit or directly grants it to the highest-priority waiter.
    ///
    /// Waiters whose deadline already elapsed are dropped from the queue
    /// without a grant: their own deadline path reports the timeout, so a grant
    /// is never delivered after its receiver's deadline.
    ///
    /// # Errors
    ///
    /// Returns [`PrioritySemaphoreError::CountOverflow`] when no waiter is
    /// queued and the permit counter cannot be incremented.
    pub fn up(&self) -> Result<(), PrioritySemaphoreError> {
        let _preempt = PreemptScope::enter();
        let waiter = {
            let mut state = self.state.lock_irqsave();
            let waiter = loop {
                let waiter = match self.policy {
                    WakePolicy::Fifo => state.waiters.pop_oldest(),
                    WakePolicy::Priority => state
                        .waiters
                        .pop_highest_by(|waiter| waiter.current_priority()),
                };
                let Some(waiter) = waiter else {
                    break None;
                };
                if waiter.expired() {
                    continue;
                }
                waiter.granted.store(true, Ordering::Release);
                break Some(waiter);
            };
            if waiter.is_none() {
                state.permits = state
                    .permits
                    .checked_add(1)
                    .ok_or(PrioritySemaphoreError::CountOverflow)?;
            }
            waiter
        };
        if let Some(waiter) = waiter {
            waiter.wake.wake();
            let _state = self.state.lock_irqsave();
            waiter.handoff_complete.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn acquire(&self, deadline: Option<MonotonicDeadline>) -> Result<(), PrioritySemaphoreError> {
        current::validate_blocking_context()?;
        if self.try_down() {
            return Ok(());
        }
        let waiter = Arc::new(PrioritySemaphoreWaiter {
            wake: current::current_thread_handle()?.wake_handle(),
            granted: AtomicBool::new(false),
            handoff_complete: AtomicBool::new(false),
            deadline,
        });
        let Some(sequence) = self.enqueue(&waiter) else {
            return Ok(());
        };
        let mut registration = PrioritySemaphoreRegistration {
            semaphore: self,
            waiter,
            sequence,
            permit_consumed: false,
        };
        loop {
            let expired =
                deadline.is_some_and(|deadline| task_runtime::monotonic_now().reached(deadline));
            {
                let mut state = self.state.lock_irqsave();
                if registration.waiter.granted.load(Ordering::Acquire) {
                    if registration.waiter.handoff_complete.load(Ordering::Acquire) {
                        registration.permit_consumed = true;
                        return Ok(());
                    }
                    drop(state);
                    core::hint::spin_loop();
                    continue;
                }
                if expired {
                    // Grant versus cancellation is decided by the same raw
                    // lock; Drop must not race a late grant after this choice.
                    registration.remove_locked(&mut state);
                    return Err(PrioritySemaphoreError::TimedOut);
                }
            }
            let CurrentParkStart::Prepared(mut park) = current::begin_current_park()? else {
                continue;
            };
            let granted = {
                let _state = self.state.lock_irqsave();
                registration.waiter.granted.load(Ordering::Acquire)
            };
            if granted {
                park.cancel()?;
                continue;
            }
            if let Some(deadline) = deadline
                && let Err(error) = park.arm_deadline(deadline)
            {
                park.cancel()?;
                return Err(error.into());
            }
            park.commit()?;
        }
    }

    /// Consumes a permit if available, otherwise returns the waiter sequence.
    fn enqueue(&self, waiter: &Arc<PrioritySemaphoreWaiter>) -> Option<u64> {
        let mut state = self.state.lock_irqsave();
        if state.permits != 0 {
            state.permits -= 1;
            return None;
        }
        Some(state.waiters.push(Arc::clone(waiter)))
    }
}

impl PrioritySemaphoreWaiter {
    fn current_priority(&self) -> u8 {
        priority_from_policy(self.wake.base_policy())
    }

    /// Returns whether this waiter's deadline passed before it could be
    /// granted. Such a waiter keeps waiting for its own deadline wakeup, which
    /// reports the timeout; a late grant would report success after it.
    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| task_runtime::monotonic_now().reached(deadline))
    }
}

impl PrioritySemaphoreRegistration<'_> {
    fn remove_locked(&self, state: &mut PrioritySemaphoreState) {
        state.waiters.remove(self.sequence);
    }
}

impl Drop for PrioritySemaphoreRegistration<'_> {
    fn drop(&mut self) {
        let restore = loop {
            let mut state = self.semaphore.state.lock_irqsave();
            self.remove_locked(&mut state);
            let granted = self.waiter.granted.load(Ordering::Acquire);
            if granted && !self.waiter.handoff_complete.load(Ordering::Acquire) {
                drop(state);
                core::hint::spin_loop();
                continue;
            }
            break !self.permit_consumed && granted;
        };
        if restore {
            // This runs from Drop, possibly while unwinding. A panic here would
            // turn a recoverable task panic into a process abort; the permit is
            // already reserved for this waiter, so best-effort return is enough.
            let _ = self.semaphore.up();
        }
    }
}

#[cfg(all(test, not(miri)))]
mod loom_models;

#[cfg(all(test, feature = "host-test"))]
mod tests {
    use core::time::Duration;

    use super::*;
    use crate::sched::SchedulePolicy;

    /// A permit must not be handed to a waiter whose deadline elapsed while it
    /// was still queued: the waiter would report success after its timeout and
    /// the permit would be lost to a live waiter.
    #[test]
    fn up_skips_a_waiter_whose_deadline_passed() {
        crate::testing::init_current_thread(SchedulePolicy::default())
            .expect("host-test scheduler context");
        let semaphore = PrioritySemaphore::new(0);
        let waiter = Arc::new(PrioritySemaphoreWaiter {
            wake: crate::thread::current::current_thread_handle()
                .expect("host-test thread context")
                .wake_handle(),
            granted: AtomicBool::new(false),
            handoff_complete: AtomicBool::new(false),
            deadline: Some(task_runtime::monotonic_now().deadline_after(Duration::ZERO)),
        });
        semaphore
            .state
            .lock_irqsave()
            .waiters
            .push(Arc::clone(&waiter));

        semaphore.up().expect("permit release");
        assert!(!waiter.granted.load(Ordering::Acquire));
        assert!(
            semaphore.try_down(),
            "the released permit must stay available"
        );
    }
}
