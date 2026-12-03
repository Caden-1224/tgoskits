//! Fixed-capacity single-producer/single-consumer message queues.
//!
//! The queue stores elements in place and never allocates. The supported
//! wiring is one logical producer and one logical consumer; a producer may be
//! the try_send_from_isr path and the consumer an ordinary task, or both may
//! be tasks that block in send / recv. Per-side IRQ-safe raw locks serialize
//! slot mutations, so a second try-path caller cannot corrupt the ring. Hard
//! IRQ producers take only that brief spinlock and a direct wake; they do not
//! allocate, print, or take a sleeping lock.
//!
//! Blocking waiters are stack-owned records published through the queue's
//! fixed per-side slot. The producer/consumer publication protocol never
//! allocates and never takes a sleeping lock.
//!
//! # Lock ordering and ISR safety
//!
//! The producer and consumer locks are independent and are never held
//! together: `try_push` holds only `producer_lock` and `try_pop` holds only
//! `consumer_lock`. `close` takes `producer_lock` for the single store that
//! publishes the closed flag, which is what makes the flag a commit point
//! shared with `try_push`: a push either observes the flag or completes
//! before `close` returns. A wait-slot notification is always issued after the
//! queue lock guard has been dropped. That notification may take the
//! scheduler's IRQ-safe runqueue locks through `ThreadWakeHandle::wake`, but
//! it never takes a sleeping lock. Callers must not hold a queue lock while
//! calling a blocking API.
//!
//! `try_send_from_isr` and `try_recv_from_isr` never sleep, allocate, print,
//! or invoke user callbacks. They may briefly spin on the per-side IRQ-save
//! raw lock, whose holder cannot be preempted locally while holding it. A
//! failed ISR send hands the element back to the caller instead of dropping it
//! in interrupt context.

use core::{
    cell::UnsafeCell,
    fmt,
    mem::MaybeUninit,
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering},
    time::Duration,
};

use crate::{
    runtime::{lock::PreemptScope, task_runtime},
    sync::RawSpinLock,
    thread::{
        TaskError, ThreadWakeHandle,
        current::{self, CurrentParkStart},
    },
    time::MonotonicDeadline,
};

/// Failure to send or receive from a Queue.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum QueueError {
    /// The queue has no free slot.
    #[error("queue is full")]
    Full,
    /// The queue has no queued element.
    #[error("queue is empty")]
    Empty,
    /// The requested timeout elapsed before the operation could complete.
    #[error("queue operation timed out")]
    Timeout,
    /// The queue has been closed.
    #[error("queue is closed")]
    Closed,
    /// The operation is illegal in this execution context, including blocking
    /// from hard IRQ or registering a second waiter on one queue side.
    #[error("queue operation is not allowed in this execution context")]
    InvalidContext,
    /// The scheduler rejected the blocking transaction.
    #[error(transparent)]
    Task(TaskError),
}

impl From<TaskError> for QueueError {
    fn from(error: TaskError) -> Self {
        match error {
            TaskError::UnsafeContext => Self::InvalidContext,
            other => Self::Task(other),
        }
    }
}

/// Failure to publish one element from the ISR-safe producer path.
///
/// The element is returned so a hard-IRQ producer can keep ownership instead of
/// running `T::drop` in interrupt context.
#[derive(Debug, Eq, PartialEq)]
pub enum TrySendError<T> {
    /// The queue has no free slot.
    Full(T),
    /// The queue has been closed.
    Closed(T),
}

impl<T> TrySendError<T> {
    /// Returns the element that could not be queued.
    pub fn into_inner(self) -> T {
        match self {
            Self::Full(item) | Self::Closed(item) => item,
        }
    }
}

/// Internal push failure that keeps the element for the caller.
#[derive(Debug)]
enum PushFailure<T> {
    Full(T),
    Closed(T),
}

/// A fixed-capacity SPSC queue with optional blocking sends and receives.
///
/// N is the element capacity and must be non-zero. Slot indices advance modulo
/// N independently of the wrapping element counters, so any non-zero capacity
/// stays correct across counter wrap. send and recv block the calling task;
/// try_send_from_isr and try_recv_from_isr are non-blocking and safe in hard
/// IRQ context.
pub struct Queue<T, const N: usize> {
    slots: UnsafeCell<[MaybeUninit<T>; N]>,
    /// Total number of elements ever pushed. Written only by the producer.
    head: AtomicUsize,
    /// Total number of elements ever popped. Written only by the consumer.
    tail: AtomicUsize,
    /// Slot the next pushed element is written to. Advanced modulo N by the
    /// producer only, so a wrapping `head` never aliases two live slots.
    write_index: AtomicUsize,
    /// Slot the next popped element is read from. Advanced modulo N by the
    /// consumer only.
    read_index: AtomicUsize,
    closed: AtomicBool,
    send_wait: WaitSlot,
    recv_wait: WaitSlot,
    producer_lock: RawSpinLock<()>,
    consumer_lock: RawSpinLock<()>,
}

struct WaitSlot {
    waiter: AtomicPtr<QueueWaiter>,
}

struct QueueWaiter {
    wake: ThreadWakeHandle,
    notifier_done: AtomicBool,
}

struct WaitRegistration<'a> {
    slot: &'a WaitSlot,
    waiter: &'a QueueWaiter,
}

impl<T, const N: usize> Queue<T, N> {
    /// Creates an empty queue with capacity N.
    ///
    /// # Compile-time constraints
    ///
    /// The const evaluation rejects N == 0 at compile time.
    pub const fn new() -> Self {
        const { assert!(N > 0, "queue capacity must be non-zero") };
        Self {
            slots: UnsafeCell::new([const { MaybeUninit::uninit() }; N]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            write_index: AtomicUsize::new(0),
            read_index: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            send_wait: WaitSlot::new(),
            recv_wait: WaitSlot::new(),
            producer_lock: RawSpinLock::new(()),
            consumer_lock: RawSpinLock::new(()),
        }
    }

    /// Returns the fixed element capacity.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Returns a snapshot of the number of queued elements.
    ///
    /// The two counters are read without a shared side lock, so a concurrent
    /// producer/consumer can move them between the loads. Clamping to N keeps
    /// the snapshot within the queue's fixed capacity; use try_send/try_recv
    /// for exact state transitions.
    pub fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        core::cmp::min(head.wrapping_sub(tail), N)
    }

    /// Returns the number of free slots.
    pub fn remaining(&self) -> usize {
        N - self.len()
    }

    /// Returns whether no elements are queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns whether every slot is occupied.
    pub fn is_full(&self) -> bool {
        self.len() >= N
    }

    /// Returns whether Queue::close has been called.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Pushes one element if a slot is free.
    ///
    /// This is the ISR-safe producer path: it never sleeps, allocates, prints,
    /// or wakes more than the single consumer waiter. It may briefly spin on
    /// the producer-side IRQ-save raw lock, whose holder cannot be preempted
    /// locally while holding it. A rejected element is returned to the caller,
    /// so the failure path runs no destructor in interrupt context.
    pub fn try_send_from_isr(&self, item: T) -> Result<(), TrySendError<T>> {
        self.try_push_notifying(item)
            .map_err(|failure| match failure {
                PushFailure::Full(item) => TrySendError::Full(item),
                PushFailure::Closed(item) => TrySendError::Closed(item),
            })
    }

    /// Pops one element if one is queued.
    ///
    /// This is the ISR-safe consumer path: it never sleeps, allocates, prints,
    /// or takes a sleeping lock. It may briefly spin on the consumer-side
    /// IRQ-save raw lock. It drains elements from a closed queue and returns
    /// `QueueError::Closed` once an empty closed queue is observed.
    pub fn try_recv_from_isr(&self) -> Result<T, QueueError> {
        match self.try_pop_notifying() {
            Err(QueueError::Empty) if self.is_closed() => Err(QueueError::Closed),
            result => result,
        }
    }

    /// Sends one element, blocking while the queue is full.
    ///
    /// None waits without a timeout; Some(Duration::ZERO) only attempts once
    /// and is a non-blocking probe that may be used without a task runtime.
    /// Returns QueueError::Timeout when the deadline expires and
    /// QueueError::Closed when the queue is closed before the element is
    /// queued.
    pub fn send(&self, item: T, timeout: Option<Duration>) -> Result<(), QueueError> {
        if timeout != Some(Duration::ZERO) {
            current::validate_blocking_context()?;
        }
        let mut item = item;
        if timeout == Some(Duration::ZERO) {
            return self
                .try_push_notifying(item)
                .map_err(|failure| match failure {
                    PushFailure::Full(_) => QueueError::Timeout,
                    PushFailure::Closed(_) => QueueError::Closed,
                });
        }

        let deadline = timeout.map(|timeout| task_runtime::monotonic_now().deadline_after(timeout));
        loop {
            match self.try_push_notifying(item) {
                Ok(()) => return Ok(()),
                Err(PushFailure::Closed(_)) => return Err(QueueError::Closed),
                Err(PushFailure::Full(returned)) => item = returned,
            }
            match self.wait_for_space(deadline) {
                Ok(()) => {}
                Err(QueueError::Timeout) => {
                    // The retry re-checks the closed flag under the producer
                    // lock, so a timeout cannot report success after close.
                    return self
                        .try_push_notifying(item)
                        .map_err(|failure| match failure {
                            PushFailure::Full(_) => QueueError::Timeout,
                            PushFailure::Closed(_) => QueueError::Closed,
                        });
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Receives one element, blocking while the queue is empty.
    ///
    /// None waits without a timeout; Some(Duration::ZERO) only attempts once
    /// and is a non-blocking probe that may be used without a task runtime.
    /// A closed queue still yields queued elements in FIFO order, then returns
    /// QueueError::Closed.
    pub fn recv(&self, timeout: Option<Duration>) -> Result<T, QueueError> {
        if timeout != Some(Duration::ZERO) {
            current::validate_blocking_context()?;
        }
        if timeout == Some(Duration::ZERO) {
            return match self.try_pop_notifying() {
                Err(QueueError::Empty) if self.is_closed() => Err(QueueError::Closed),
                Err(QueueError::Empty) => Err(QueueError::Timeout),
                result => result,
            };
        }

        let deadline = timeout.map(|timeout| task_runtime::monotonic_now().deadline_after(timeout));
        loop {
            match self.try_pop_notifying() {
                Ok(item) => return Ok(item),
                Err(QueueError::Empty) => {}
                Err(error) => return Err(error),
            }
            if self.is_closed() {
                return Err(QueueError::Closed);
            }
            if deadline.is_some_and(|deadline| task_runtime::monotonic_now().reached(deadline)) {
                return self.try_pop_notifying().map_err(|_| QueueError::Timeout);
            }
            match self.wait_for_item(deadline) {
                Ok(()) => {}
                Err(QueueError::Timeout) => {
                    return match self.try_pop_notifying() {
                        Err(QueueError::Empty) if self.is_closed() => Err(QueueError::Closed),
                        Err(QueueError::Empty) => Err(QueueError::Timeout),
                        result => result,
                    };
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Closes the queue and wakes both blocked sides.
    ///
    /// Later sends fail with QueueError::Closed; receives drain any elements
    /// already queued and then fail with Closed. The flag is published under
    /// the producer lock, so it is the commit point shared with `try_push`:
    /// after this returns no send can still be in flight. Blocking senders and
    /// receivers are woken, so this is safe to call while either side blocks.
    pub fn close(&self) {
        {
            let _producer = self.producer_lock.lock_irqsave();
            self.closed.store(true, Ordering::Release);
        }
        self.recv_wait.notify();
        self.send_wait.notify();
    }

    fn try_push_notifying(&self, item: T) -> Result<(), PushFailure<T>> {
        match self.try_push(item) {
            Ok(()) => {
                self.recv_wait.notify();
                Ok(())
            }
            Err(failure) => Err(failure),
        }
    }

    fn try_pop_notifying(&self) -> Result<T, QueueError> {
        match self.try_pop() {
            Ok(item) => {
                self.send_wait.notify();
                Ok(item)
            }
            Err(error) => Err(error),
        }
    }

    /// Advances one slot index modulo N without touching the wrapping counters.
    const fn next_slot(index: usize) -> usize {
        if index + 1 == N { 0 } else { index + 1 }
    }

    fn try_push(&self, item: T) -> Result<(), PushFailure<T>> {
        let _producer = self.producer_lock.lock_irqsave();
        // close() publishes the flag under this same lock, so a push either
        // observes the close or completes before close() returns.
        if self.closed.load(Ordering::Acquire) {
            return Err(PushFailure::Closed(item));
        }
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= N {
            return Err(PushFailure::Full(item));
        }
        let index = self.write_index.load(Ordering::Relaxed);
        // SAFETY: the producer is the only writer of head and write_index;
        // tail can only advance, so this slot is not readable by the consumer
        // until the release store below publishes it.
        unsafe {
            (*self.slots.get())[index].write(item);
        }
        self.write_index
            .store(Self::next_slot(index), Ordering::Relaxed);
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    fn try_pop(&self) -> Result<T, QueueError> {
        let _consumer = self.consumer_lock.lock_irqsave();
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if head == tail {
            return Err(QueueError::Empty);
        }
        let index = self.read_index.load(Ordering::Relaxed);
        // SAFETY: the consumer is the only reader of tail and read_index; the
        // acquire load of head observes the producer's release store before
        // this read, and the tail release store below prevents slot reuse
        // before the element has been moved out.
        let item = unsafe { (*self.slots.get())[index].assume_init_read() };
        self.read_index
            .store(Self::next_slot(index), Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Ok(item)
    }

    fn wait_for_space(&self, deadline: Option<MonotonicDeadline>) -> Result<(), QueueError> {
        self.wait_until(deadline, &self.send_wait, || !self.is_full())
    }

    fn wait_for_item(&self, deadline: Option<MonotonicDeadline>) -> Result<(), QueueError> {
        self.wait_until(deadline, &self.recv_wait, || !self.is_empty())
    }

    fn wait_until(
        &self,
        deadline: Option<MonotonicDeadline>,
        slot: &WaitSlot,
        ready: impl Fn() -> bool,
    ) -> Result<(), QueueError> {
        let waiter = QueueWaiter::new()?;
        slot.register(&waiter)?;
        let _registration = WaitRegistration {
            slot,
            waiter: &waiter,
        };
        if ready() {
            return Ok(());
        }
        if self.is_closed() {
            return Err(QueueError::Closed);
        }
        if deadline.is_some_and(|deadline| task_runtime::monotonic_now().reached(deadline)) {
            return Err(QueueError::Timeout);
        }
        match current::begin_current_park()? {
            CurrentParkStart::Notified => Ok(()),
            CurrentParkStart::Prepared(mut park) => {
                if let Some(deadline) = deadline
                    && let Err(error) = park.arm_deadline(deadline)
                {
                    park.cancel()?;
                    return Err(QueueError::Task(error));
                }
                let resume = park.commit()?;
                if resume.deadline_expired() {
                    return Err(QueueError::Timeout);
                }
                Ok(())
            }
        }
    }
}

impl<T, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> fmt::Debug for Queue<T, N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Queue")
            .field("len", &self.len())
            .field("capacity", &N)
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl<T, const N: usize> Drop for Queue<T, N> {
    fn drop(&mut self) {
        let mut tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        let mut index = self.read_index.load(Ordering::Relaxed);
        while tail != head {
            // SAFETY: every slot in tail..head was initialized by the producer
            // and has not been consumed; read_index names the oldest one.
            unsafe {
                (*self.slots.get())[index].assume_init_drop();
            }
            index = Self::next_slot(index);
            tail = tail.wrapping_add(1);
        }
    }
}

// SAFETY:
// - Every slot access on the producer side is serialized by producer_lock and
//   every access on the consumer side by consumer_lock; both locks disable
//   local IRQs before acquisition, so a hard-IRQ producer cannot interleave
//   with a task-side producer on the same CPU.
// - The only cross-side communication is through head/tail acquire-release
//   pairs: a slot is written before head is published and read only after
//   head is observed; tail is published after the read, before the producer
//   may reuse the slot.
// - T: Send allows initialized values to move between the two execution
//   contexts that may hold the queue.
// - Each WaitSlot stores only a stack-owned QueueWaiter pointer. Registration
//   is an exclusive CAS; the notifier swaps the pointer before using it; and
//   unregister waits for notifier_done before the stack record is dropped, so
//   the notifier's raw access cannot outlive the waiter.
unsafe impl<T: Send, const N: usize> Sync for Queue<T, N> {}

impl WaitSlot {
    const fn new() -> Self {
        Self {
            waiter: AtomicPtr::new(ptr::null_mut()),
        }
    }

    fn register(&self, waiter: &QueueWaiter) -> Result<(), QueueError> {
        self.waiter
            .compare_exchange(
                ptr::null_mut(),
                ptr::from_ref(waiter).cast_mut(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| QueueError::InvalidContext)
    }

    fn notify(&self) {
        // Enter preemption protection before taking the waiter. A task-context
        // waiter woken by this notification can run immediately and spin in
        // unregister until notifier_done is published, so taking the waiter
        // before this scope would let a preempting timer park the notifier
        // behind that spin forever. Hard IRQ is already non-preemptible.
        //
        // The guard must not be replaced by a plain "is a waiter registered"
        // probe: only the swap below is an RMW on the same location as
        // registration, and that ordering is what makes a producer that sees no
        // waiter imply that the waiter's own readiness check observes the
        // published element.
        let _preempt = (!task_runtime::in_hard_irq()).then(PreemptScope::enter);
        let waiter = self.waiter.swap(ptr::null_mut(), Ordering::AcqRel);
        if waiter.is_null() {
            return;
        }
        // SAFETY: register publishes a stack-owned waiter only while its
        // WaitRegistration is alive. unregister observes this swap and waits
        // for notifier_done before allowing the waiter to drop.
        let waiter = unsafe { &*waiter };
        waiter.wake.wake();
        waiter.notifier_done.store(true, Ordering::Release);
    }

    fn unregister(&self, waiter: &QueueWaiter) {
        if self
            .waiter
            .compare_exchange(
                ptr::from_ref(waiter).cast_mut(),
                ptr::null_mut(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            while !waiter.notifier_done.load(Ordering::Acquire) {
                core::hint::spin_loop();
            }
        }
    }
}

impl QueueWaiter {
    fn new() -> Result<Self, QueueError> {
        Ok(Self {
            wake: current::current_thread_handle()?.wake_handle(),
            notifier_done: AtomicBool::new(false),
        })
    }
}

impl Drop for WaitRegistration<'_> {
    fn drop(&mut self) {
        self.slot.unregister(self.waiter);
    }
}

#[cfg(all(test, feature = "host-test"))]
mod tests {
    use super::*;

    /// The element counters wrap, so a slot index taken from `head % N` aliases
    /// two live elements across the wrap whenever N does not divide the counter
    /// modulus. Slot indices advance on their own, so a queue that already
    /// wrapped keeps every element in FIFO order for any capacity.
    #[test]
    fn wrapped_counters_keep_distinct_slots_for_any_capacity() {
        let queue: Queue<u32, 3> = Queue::new();
        queue.head.store(usize::MAX - 1, Ordering::Relaxed);
        queue.tail.store(usize::MAX - 1, Ordering::Relaxed);

        for value in 1..=3 {
            queue.try_push(value).expect("free slot");
        }
        assert_eq!(queue.len(), 3);
        for value in 1..=3 {
            assert_eq!(queue.try_pop(), Ok(value));
        }
    }
}
