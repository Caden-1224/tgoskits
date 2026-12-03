//! Priority-ordered task-context wait queues.

use alloc::sync::Arc;
use core::{
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::Duration,
};

use crate::{
    runtime::{lock::PreemptTicketLock, task_runtime},
    sync::priority_order::{OrderedWaiters, priority_from_policy},
    thread::{
        TaskError, ThreadWakeHandle,
        current::{self, CurrentParkStart},
    },
    time::MonotonicDeadline,
};

/// Waiter selection policy for [`PriorityWaitQueue`] and [`super::PrioritySemaphore`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WakePolicy {
    /// Wake the oldest waiter; this is the behavior of [`crate::sync::WaitQueue`]
    /// and [`crate::sync::Semaphore`].
    #[default]
    Fifo,
    /// Wake the waiter with the highest current scheduling priority.
    ///
    /// A waiter whose scheduling policy changes while blocked is ordered by
    /// its policy at wake time. Equal priorities retain FIFO order.
    Priority,
}

/// A task-context wait queue that can wake the highest-priority waiter first.
///
/// This is an independent type: the existing FIFO [`crate::sync::WaitQueue`]
/// and [`crate::sync::Semaphore`] are intentionally unchanged. Waiter
/// membership, timeout removal, and notification all use one queue lock, so a
/// timed-out waiter can never consume a later notification.
///
/// Conditions passed to the `wait_until*` methods must be side-effect free:
/// they may be evaluated more than once without an external state lock.
pub struct PriorityWaitQueue {
    policy: WakePolicy,
    waiters: PreemptTicketLock<OrderedWaiters<Arc<PriorityWaiter>>>,
    notification_generation: AtomicU32,
}

struct PriorityWaiter {
    wake: ThreadWakeHandle,
    notified: AtomicBool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitOutcome {
    Condition,
    Notified,
    OtherWake,
    TimedOut,
}

struct PriorityWaitRegistration<'a> {
    queue: &'a PriorityWaitQueue,
    sequence: u64,
}

impl PriorityWaiter {
    fn current_priority(&self) -> u8 {
        priority_from_policy(self.wake.base_policy())
    }
}

impl PriorityWaitQueue {
    /// Creates an empty priority-ordered wait queue.
    pub const fn new() -> Self {
        Self::with_policy(WakePolicy::Priority)
    }

    /// Creates an empty wait queue with an explicit wake policy.
    pub const fn with_policy(policy: WakePolicy) -> Self {
        Self {
            policy,
            waiters: PreemptTicketLock::new(OrderedWaiters::new()),
            notification_generation: AtomicU32::new(0),
        }
    }

    /// Returns this queue's wake policy.
    pub const fn policy(&self) -> WakePolicy {
        self.policy
    }

    /// Blocks the current thread until one notification selects it.
    #[track_caller]
    pub fn wait(&self) {
        loop {
            match self
                .wait_once(None, &|| false)
                .expect("priority wait-queue park must satisfy scheduler invariants")
            {
                WaitOutcome::Notified => return,
                WaitOutcome::OtherWake => {}
                WaitOutcome::Condition | WaitOutcome::TimedOut => {
                    unreachable!("an unconditional priority wait cannot satisfy a condition")
                }
            }
        }
    }

    /// Blocks until one notification selects this waiter or `timeout` elapses.
    ///
    /// Returns `true` only when the deadline won removal from the queue.
    #[track_caller]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = task_runtime::monotonic_now().deadline_after(timeout);
        loop {
            if task_runtime::monotonic_now().reached(deadline) {
                return true;
            }
            match self
                .wait_once(Some(deadline), &|| false)
                .expect("timed priority wait must satisfy scheduler invariants")
            {
                WaitOutcome::Notified => return false,
                WaitOutcome::OtherWake => {}
                WaitOutcome::TimedOut => {
                    if task_runtime::monotonic_now().reached(deadline) {
                        return true;
                    }
                }
                WaitOutcome::Condition => {
                    unreachable!("an unconditional priority wait cannot satisfy a condition")
                }
            }
        }
    }

    /// Blocks until `condition` observes true and one notification selects this waiter.
    #[track_caller]
    pub fn wait_until<F>(&self, condition: F)
    where
        F: Fn() -> bool,
    {
        loop {
            if condition() {
                return;
            }
            match self
                .wait_once(None, &condition)
                .expect("conditional priority wait must satisfy scheduler invariants")
            {
                WaitOutcome::Condition => return,
                WaitOutcome::Notified | WaitOutcome::OtherWake => {}
                WaitOutcome::TimedOut => {
                    unreachable!("an untimed priority wait cannot time out")
                }
            }
        }
    }

    /// Blocks until `condition` becomes true or the relative timeout elapses.
    ///
    /// Returns `true` for timeout and `false` when the condition wins.
    #[track_caller]
    pub fn wait_timeout_until<F>(&self, timeout: Duration, condition: F) -> bool
    where
        F: Fn() -> bool,
    {
        self.wait_until_deadline(
            task_runtime::monotonic_now().deadline_after(timeout),
            condition,
        )
    }

    /// Blocks until `condition` becomes true or an absolute deadline elapses.
    ///
    /// Returns `true` for timeout and `false` when the condition wins.
    #[track_caller]
    pub fn wait_until_deadline<F>(&self, deadline: MonotonicDeadline, condition: F) -> bool
    where
        F: Fn() -> bool,
    {
        loop {
            if task_runtime::monotonic_now().reached(deadline) {
                return !condition();
            }
            if condition() {
                return false;
            }
            match self
                .wait_once(Some(deadline), &condition)
                .expect("timed conditional priority wait must satisfy scheduler invariants")
            {
                WaitOutcome::Condition => return false,
                WaitOutcome::TimedOut => return !condition(),
                WaitOutcome::Notified | WaitOutcome::OtherWake => {}
            }
        }
    }

    /// Selects and wakes one waiter according to this queue's wake policy.
    ///
    /// # Panics
    ///
    /// Panics in hard IRQ context. IRQ producers must use
    /// [`crate::sync::irq::IrqWaitCell`] to wake one fixed service thread.
    pub fn notify_one(&self) -> bool {
        assert_task_context_notification();
        let waiter = {
            let mut waiters = self.waiters.lock();
            self.bump_notification_generation();
            let waiter = match self.policy {
                WakePolicy::Fifo => waiters.pop_oldest(),
                WakePolicy::Priority => waiters.pop_highest_by(|waiter| waiter.current_priority()),
            };
            if let Some(waiter) = &waiter {
                waiter.notified.store(true, Ordering::Release);
            }
            waiter
        };
        if let Some(waiter) = waiter {
            waiter.wake.wake();
            true
        } else {
            false
        }
    }

    /// Wakes every waiter in wake-policy order.
    ///
    /// # Panics
    ///
    /// Panics in hard IRQ context. IRQ producers must use
    /// [`crate::sync::irq::IrqWaitCell`] to wake one fixed service thread.
    pub fn notify_all(&self) {
        assert_task_context_notification();
        let waiters = {
            let mut waiters = self.waiters.lock();
            self.bump_notification_generation();
            let mut drained = alloc::vec::Vec::new();
            loop {
                let waiter = match self.policy {
                    WakePolicy::Fifo => waiters.pop_oldest(),
                    WakePolicy::Priority => {
                        waiters.pop_highest_by(|waiter| waiter.current_priority())
                    }
                };
                let Some(waiter) = waiter else {
                    break;
                };
                waiter.notified.store(true, Ordering::Release);
                drained.push(waiter);
            }
            drained
        };
        for waiter in waiters {
            waiter.wake.wake();
        }
    }

    fn bump_notification_generation(&self) {
        self.notification_generation
            .try_update(Ordering::Release, Ordering::Relaxed, |generation| {
                generation.checked_add(1)
            })
            .unwrap_or_else(|_| panic!("priority wait-queue notification generation exhausted"));
    }

    fn wait_once(
        &self,
        deadline: Option<MonotonicDeadline>,
        condition: &dyn Fn() -> bool,
    ) -> Result<WaitOutcome, TaskError> {
        let observed_generation = self.notification_generation.load(Ordering::Acquire);
        if condition() {
            return Ok(WaitOutcome::Condition);
        }
        let waiter = Arc::new(PriorityWaiter {
            wake: current::current_thread_handle()?.wake_handle(),
            notified: AtomicBool::new(false),
        });
        let sequence = {
            let mut waiters = self.waiters.lock();
            if self.notification_generation.load(Ordering::Acquire) != observed_generation {
                return Ok(WaitOutcome::OtherWake);
            }
            waiters.push(Arc::clone(&waiter))
        };
        let _registration = PriorityWaitRegistration {
            queue: self,
            sequence,
        };
        loop {
            let expired =
                deadline.is_some_and(|deadline| task_runtime::monotonic_now().reached(deadline));
            {
                let mut waiters = self.waiters.lock();
                if waiter.notified.load(Ordering::Acquire) {
                    return Ok(WaitOutcome::Notified);
                }
                if expired {
                    waiters.remove(sequence);
                    return Ok(WaitOutcome::TimedOut);
                }
            }
            let mut park = match current::begin_current_park()? {
                CurrentParkStart::Notified => continue,
                CurrentParkStart::Prepared(park) => park,
            };
            if waiter.notified.load(Ordering::Acquire) {
                park.cancel()?;
                continue;
            }
            if let Some(deadline) = deadline
                && let Err(error) = park.arm_deadline(deadline)
            {
                park.cancel()?;
                return Err(error);
            }
            park.commit()?;
        }
    }
}

impl Default for PriorityWaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PriorityWaitRegistration<'_> {
    fn drop(&mut self) {
        let _ = self.queue.waiters.lock().remove(self.sequence);
    }
}

fn assert_task_context_notification() {
    assert!(
        !task_runtime::in_hard_irq(),
        "PriorityWaitQueue notification is task-context-only; use IrqWaitCell from hard IRQ"
    );
}

#[cfg(all(test, not(miri)))]
mod loom_models;
