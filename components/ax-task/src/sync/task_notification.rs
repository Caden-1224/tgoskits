use alloc::sync::Arc;
use core::time::Duration;

use crate::{
    runtime::{IrqGuardSource, context::wake_exact_park, lock::IrqTicketLock, task_runtime},
    thread::{
        TaskError, ThreadCore, ThreadState,
        current::{self, CurrentParkStart},
    },
    time::MonotonicDeadline,
};

/// A failed task notification operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TaskNotificationError {
    /// The target task exited.
    #[error("notification target exited")]
    Exited,
    /// The one-slot inbox is reserved by its owner for another operation.
    #[error("notification slot is busy")]
    Busy,
    /// A wait expired without consuming a notification.
    #[error("notification wait timed out")]
    Timeout,
    /// The runtime rejected the wait.
    #[error(transparent)]
    Task(#[from] TaskError),
}

/// Access to the current task's one-slot notification.
///
/// Only the owning task may wait. All 32-bit values, including zero, can be
/// pending. Each successful wait consumes one value.
pub struct TaskNotification {
    state: IrqTicketLock<Slot>,
}

#[derive(Debug)]
struct Slot {
    pending: Option<u32>,
    waiting: Option<u64>,
    reserved: bool,
}

/// Exclusive reservation of the calling task's notification inbox.
/// Existing senders cannot overwrite the reserved operation's value.
pub struct TaskNotificationReservation {
    sender: TaskNotificationSender,
}

impl core::fmt::Debug for TaskNotification {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TaskNotification").finish_non_exhaustive()
    }
}

/// A fixed target for task and interrupt notifications.
///
/// The sender keeps the target slot alive but does not keep the target
/// runnable or prevent the scheduler from reclaiming its execution resources.
/// Create, clone and drop senders in task context; an ISR may borrow one.
#[derive(Clone)]
pub struct TaskNotificationSender {
    target: Arc<ThreadCore>,
}

impl core::fmt::Debug for TaskNotificationSender {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TaskNotificationSender")
            .field("target", &self.target.id())
            .finish()
    }
}

impl TaskNotificationSender {
    pub(crate) fn new(target: Arc<ThreadCore>) -> Self {
        Self { target }
    }

    /// Publishes `value`, overwriting any unread notification.
    ///
    /// # Errors
    ///
    /// Returns [`TaskNotificationError::Exited`] if the target has exited.
    pub fn send(&self, value: u32) -> Result<(), TaskNotificationError> {
        self.send_from_isr(value)
    }

    /// Publishes a value from interrupt context without allocation or sleep.
    /// Short slot and scheduler locks may spin under cross-CPU contention.
    ///
    /// # Errors
    ///
    /// Returns [`TaskNotificationError::Exited`] if the target has exited.
    /// A successful send publishes a value; it does not guarantee when the
    /// target will be scheduled or that a later send will not overwrite it.
    pub fn send_from_isr(&self, value: u32) -> Result<(), TaskNotificationError> {
        self.publish(value, false).map(|_| ())
    }

    fn publish(&self, value: u32, reserved: bool) -> Result<Option<u64>, TaskNotificationError> {
        let generation = {
            let mut state = self
                .target
                .notification
                .state
                .lock(IrqGuardSource::TaskNotificationTicket);
            if self.target.state() == ThreadState::Exited {
                return Err(TaskNotificationError::Exited);
            }
            if state.reserved != reserved {
                return Err(TaskNotificationError::Busy);
            }
            state.pending = Some(value);
            state.waiting
        };
        Ok(generation.filter(|generation| wake_exact_park(&self.target, *generation)))
    }
}

impl TaskNotification {
    pub(crate) const fn new() -> Self {
        Self {
            state: IrqTicketLock::new(Slot {
                pending: None,
                waiting: None,
                reserved: false,
            }),
        }
    }

    /// Serializes publishing `Exited` with slot writes without waking.
    pub(crate) fn exit(
        &self,
        transition: impl FnOnce() -> Result<(), TaskError>,
    ) -> Result<(), TaskError> {
        let mut state = self.state.lock(IrqGuardSource::TaskNotificationTicket);
        transition()?;
        state.pending = None;
        state.waiting = None;
        Ok(())
    }

    /// Returns a sender for the calling task from task context.
    ///
    /// # Errors
    ///
    /// Returns the runtime context error from hard IRQ or without a current task.
    pub fn current_sender() -> Result<TaskNotificationSender, TaskError> {
        if task_runtime::in_hard_irq() {
            return Err(TaskError::UnsafeContext);
        }
        Ok(current::current_thread_handle()?.notification_sender())
    }

    /// Reserve the current task's empty inbox until the returned lease is dropped.
    pub fn reserve() -> Result<TaskNotificationReservation, TaskNotificationError> {
        current::validate_blocking_context()?;
        let sender = current::current_thread_handle()?.notification_sender();
        {
            let mut slot = sender
                .target
                .notification
                .state
                .lock(IrqGuardSource::TaskNotificationTicket);
            if slot.reserved || slot.pending.is_some() {
                return Err(TaskNotificationError::Busy);
            }
            slot.reserved = true;
        }
        Ok(TaskNotificationReservation { sender })
    }

    /// Consumes a pending value or waits for one on the current task's slot.
    /// `None` waits indefinitely; a zero timeout checks once without parking.
    ///
    /// # Errors
    ///
    /// Returns [`TaskNotificationError::Timeout`] if the deadline is reached
    /// before taking a value, leaving it pending. An invalid blocking context
    /// returns [`TaskNotificationError::Task`] even for a zero timeout.
    pub fn wait(timeout: Option<Duration>) -> Result<u32, TaskNotificationError> {
        Self::wait_inner(timeout, None)
    }

    fn wait_inner(
        timeout: Option<Duration>,
        owner: Option<&Arc<ThreadCore>>,
    ) -> Result<u32, TaskNotificationError> {
        current::validate_blocking_context()?;
        let poll = timeout == Some(Duration::ZERO);
        let deadline = timeout
            .filter(|_| !poll)
            .map(|duration| task_runtime::monotonic_now().deadline_after(duration));
        let current = current::current_thread_handle()?;
        let core = current.runtime_core_arc();
        if owner.is_some_and(|target| !Arc::ptr_eq(target, core)) {
            return Err(TaskNotificationError::Busy);
        }
        let slot = &core.notification;
        loop {
            if let Some(value) = slot
                .state
                .lock(IrqGuardSource::TaskNotificationTicket)
                .take_before(deadline, owner.is_some())?
            {
                return Ok(value);
            }
            if poll {
                return Err(TaskNotificationError::Timeout);
            }
            let CurrentParkStart::Prepared(mut park) = current::begin_current_park()? else {
                continue;
            };
            let ready = {
                let mut state = slot.state.lock(IrqGuardSource::TaskNotificationTicket);
                let ready = state.take_before(deadline, owner.is_some());
                if ready == Ok(None) {
                    state.waiting = Some(park.generation());
                }
                ready
            };
            if ready != Ok(None) {
                park.cancel()?;
                return ready.map(|value| value.expect("nonempty notification"));
            }
            let _registration = Registration(slot);
            if let Some(deadline) = deadline
                && let Err(error) = park.arm_deadline(deadline)
            {
                park.cancel()?;
                return Err(error.into());
            }
            park.commit()?;
        }
    }
}

impl TaskNotificationReservation {
    /// Wait on the reserved inbox (only its owning task can wait).
    pub fn wait(&self, timeout: Option<Duration>) -> Result<u32, TaskNotificationError> {
        TaskNotification::wait_inner(timeout, Some(&self.sender.target))
    }

    /// Observe the registered exact park of this wait, if any.
    pub fn waiting_park(&self) -> Option<u64> {
        self.sender
            .target
            .notification
            .state
            .lock(IrqGuardSource::TaskNotificationTicket)
            .waiting
    }

    /// Publish from IRQ or task context. Returns the park generation if the
    /// scheduler accepted the exact wake, or `None` for a pending value alone.
    pub fn notify(&self, value: u32) -> Result<Option<u64>, TaskNotificationError> {
        self.sender.publish(value, true)
    }
}

impl Drop for TaskNotificationReservation {
    fn drop(&mut self) {
        let mut slot = self
            .sender
            .target
            .notification
            .state
            .lock(IrqGuardSource::TaskNotificationTicket);
        slot.pending = None;
        slot.reserved = false;
    }
}

impl Slot {
    fn take_before(
        &mut self,
        deadline: Option<MonotonicDeadline>,
        reserved: bool,
    ) -> Result<Option<u32>, TaskNotificationError> {
        if self.reserved != reserved {
            return Err(TaskNotificationError::Busy);
        }
        if deadline.is_some_and(|deadline| task_runtime::monotonic_now().reached(deadline)) {
            return Err(TaskNotificationError::Timeout);
        }
        Ok(self.pending.take())
    }
}

struct Registration<'a>(&'a TaskNotification);

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.0
            .state
            .lock(IrqGuardSource::TaskNotificationTicket)
            .waiting = None;
    }
}
