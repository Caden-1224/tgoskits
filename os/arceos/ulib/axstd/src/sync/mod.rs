//! Useful synchronization primitives.

#[cfg(feature = "alloc")]
#[doc(no_inline)]
pub use alloc::sync::{Arc, Weak};
#[doc(no_inline)]
pub use core::sync::atomic;

pub use ax_runtime::task::sync::{dump_lockdep_trace, set_lockdep_trace_enabled};

mod mutex;

#[doc(no_inline)]
pub use ax_runtime::task::sync::{
    EventGroup, EventGroupError, EventWaitMode, PrioritySemaphore, PrioritySemaphoreError,
    PriorityWaitQueue, Queue, QueueError, TaskNotification, TaskNotificationError,
    TaskNotificationSender, WakePolicy,
};
pub use ax_runtime::task::thread::TaskError;

pub use self::mutex::{Mutex, MutexGuard}; // never used in IRQ context
