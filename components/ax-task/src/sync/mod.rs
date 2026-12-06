//! Scheduler-owned locks, wait queues and IRQ waiting.
//!
//! Runtime providers use [`crate::runtime::sync`] for PI, blocking and lockdep
//! capabilities. The bridge shares the scheduler's waiters, donation graph
//! and wakeup state.

#[doc(hidden)]
pub(crate) mod bridge;
mod context;
mod event_group;
pub use event_group::{EventGroup, EventGroupError, EventWaitMode};
mod migration;
pub use migration::MigrationGuard;
mod local_lock;
#[cfg(feature = "lockdep")]
pub(crate) mod lockdep;
pub(crate) mod mutex;
#[cfg(feature = "host-test")]
#[doc(hidden)]
pub mod priority_order;
#[cfg(not(feature = "host-test"))]
mod priority_order;
mod priority_semaphore;
mod priority_wait_queue;
mod queue;
pub use priority_semaphore::{PrioritySemaphore, PrioritySemaphoreError};
pub use priority_wait_queue::{PriorityWaitQueue, WakePolicy};
pub use queue::{Queue, QueueError, TrySendError};
mod rt_rwlock;
mod rt_spin;
mod rwsem;
mod semaphore;
#[cfg(feature = "fault-injection")]
pub use semaphore::fail_next_semaphore_timer_registration;
pub use semaphore::{Semaphore, SemaphoreError};
mod spin;
mod task_notification;
pub use local_lock::{LocalLock, LocalLockGuard};
pub use rt_rwlock::{RtSpinRwLock, RtSpinRwLockReadGuard, RtSpinRwLockWriteGuard};
use rt_spin::RtCriticalGuard;
pub use rt_spin::{RtSpinLock, RtSpinLockGuard};
pub use rwsem::{RwSemaphore, RwSemaphoreBackend, RwSemaphoreReadGuard, RwSemaphoreWriteGuard};
pub use task_notification::{TaskNotification, TaskNotificationError, TaskNotificationSender};
#[cfg(feature = "lockdep")]
pub use {
    self::lockdep::LockSubclass, self::lockdep::dump_lockdep_trace,
    self::lockdep::set_lockdep_trace_enabled,
};

pub use self::mutex::{
    InterruptibleMutexExt, LockdepMutexExt, Mutex, MutexBackend, MutexGuard, PiMutexLockInterrupted,
};
#[cfg(not(feature = "lockdep"))]
pub type LockSubclass = u32;
#[cfg(not(feature = "lockdep"))]
pub const fn set_lockdep_trace_enabled(_enabled: bool) {}
#[cfg(not(feature = "lockdep"))]
pub const fn dump_lockdep_trace() {}

pub use self::context::{
    IrqReturnPreemptGuard, IrqSaveGuard, PreemptGuard, PreemptIrqSaveGuard, hardirq_enter,
    hardirq_exit,
};
pub use crate::sync::{
    spin::{
        RawSpinLock, RawSpinLockGuard, RawSpinLockIrqSaveBackend, RawSpinLockIrqSaveGuard,
        RawSpinLockUnpinnedGuard, RawSpinRwLock, RawSpinRwLockIrqSaveReadGuard,
        RawSpinRwLockIrqSaveWriteGuard, RawSpinRwLockReadGuard, RawSpinRwLockUnpinnedReadGuard,
        RawSpinRwLockUnpinnedWriteGuard, RawSpinRwLockWriteGuard,
    },
    wait_queue::{
        WaitQueue, WaitQueueRegistration, WaitQueueWakeOutcome, WaitQueueWakeToken,
        wait_until_registered,
    },
};

pub mod irq;

pub mod membarrier;

pub(crate) mod wait_queue;
pub use self::wait_queue::{sleep, sleep_until};
