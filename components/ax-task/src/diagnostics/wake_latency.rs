//! One in-flight `rtos-perf` sleep on a single CPU. No event log is written from IRQ context.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::{runtime::task_runtime, thread::ThreadId};

static WAKEE: AtomicU64 = AtomicU64::new(0);
static IRQ_NS: AtomicU64 = AtomicU64::new(0);
static READY_IRQ_NS: AtomicU64 = AtomicU64::new(0);
static READY_NS: AtomicU64 = AtomicU64::new(0);
static SCHEDULER_NS: AtomicU64 = AtomicU64::new(0);
static SWITCH_TAIL_NS: AtomicU64 = AtomicU64::new(0);

/// Arms one sample. Call only from the measured task on a single-CPU target.
pub fn arm(wakee: u64) {
    assert_ne!(wakee, 0);
    assert_eq!(WAKEE.load(Relaxed), 0);
    READY_IRQ_NS.store(0, Relaxed);
    READY_NS.store(0, Relaxed);
    SCHEDULER_NS.store(0, Relaxed);
    SWITCH_TAIL_NS.store(0, Relaxed);
    WAKEE.store(wakee, Relaxed);
}

/// Disarms the sample and returns the timer entry, ready enqueue, first
/// scheduler safe-point entry and incoming switch-tail timestamps, in nanoseconds.
/// The scheduler and switch-tail events are recorded only on bare-metal RV32.
/// A zero timestamp denotes an unrecorded event, not a latency of zero.
pub fn finish() -> [u64; 4] {
    WAKEE.store(0, Relaxed);
    [
        READY_IRQ_NS.load(Relaxed),
        READY_NS.load(Relaxed),
        SCHEDULER_NS.load(Relaxed),
        SWITCH_TAIL_NS.load(Relaxed),
    ]
}

/// Delimits the timer handler that can publish the matching ready event.
pub struct TimerIrq(bool);

impl TimerIrq {
    /// Records entry to the timer handler (after architecture trap entry and IRQ dispatch).
    pub fn enter(now_ns: u64) -> Self {
        let active = WAKEE.load(Relaxed) != 0;
        if active {
            IRQ_NS.store(now_ns, Relaxed);
        }
        Self(active)
    }
}

impl Drop for TimerIrq {
    fn drop(&mut self) {
        if self.0 {
            IRQ_NS.store(0, Relaxed);
        }
    }
}

pub(crate) fn record_ready(thread: ThreadId) {
    if WAKEE.load(Relaxed) != thread.as_u64() || READY_NS.load(Relaxed) != 0 {
        return;
    }
    READY_IRQ_NS.store(IRQ_NS.load(Relaxed), Relaxed);
    READY_NS.store(task_runtime::monotonic_now().as_nanos(), Relaxed);
}

#[cfg(all(target_arch = "riscv32", target_os = "none"))]
pub(crate) fn record_scheduler_entry() {
    if WAKEE.load(Relaxed) != 0 && READY_NS.load(Relaxed) != 0 && SCHEDULER_NS.load(Relaxed) == 0 {
        SCHEDULER_NS.store(task_runtime::monotonic_now().as_nanos(), Relaxed);
    }
}

#[cfg(all(target_arch = "riscv32", target_os = "none"))]
pub(crate) fn record_switch_tail(incoming: ThreadId) {
    if WAKEE.load(Relaxed) == incoming.as_u64()
        && SCHEDULER_NS.load(Relaxed) != 0
        && SWITCH_TAIL_NS.load(Relaxed) == 0
    {
        SWITCH_TAIL_NS.store(task_runtime::monotonic_now().as_nanos(), Relaxed);
    }
}
