//! One in-flight `rtos-perf` sleep on a nominated CPU. No IRQ-side event log.

use core::{
    marker::PhantomData,
    sync::atomic::{
        AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};

use crate::{runtime::task_runtime, thread::ThreadId};

static WAKEE: AtomicU64 = AtomicU64::new(0);
static OWNER_HART: AtomicUsize = AtomicUsize::new(0);
static IRQ_NS: AtomicU64 = AtomicU64::new(0);
static READY_IRQ_NS: AtomicU64 = AtomicU64::new(0);
static READY_NS: AtomicU64 = AtomicU64::new(0);
static SCHEDULER_NS: AtomicU64 = AtomicU64::new(0);
static SWITCH_TAIL_NS: AtomicU64 = AtomicU64::new(0);

// The RV32 bare-metal profiling app runs in M-mode on both P4 and QEMU.
// A CSR read also works in IRQ/lock hooks where acquiring a guard can recurse.
#[cfg(all(feature = "smp", target_arch = "riscv32", target_os = "none"))]
pub(super) fn hart_key() -> usize {
    let hart: usize;
    // SAFETY: the RV32 bare-metal runtime uses machine mode.
    unsafe {
        core::arch::asm!("csrr {hart}, mhartid", hart = out(reg) hart, options(nomem, nostack))
    };
    hart.wrapping_add(1)
}

#[cfg(not(all(feature = "smp", target_arch = "riscv32", target_os = "none")))]
pub(super) const fn hart_key() -> usize {
    1
}

const RESERVED: usize = usize::MAX;

pub(super) fn on_measured_hart(slot: &AtomicUsize) -> bool {
    slot.load(Acquire) == hart_key()
}

pub(super) struct SampleSlot {
    owner: &'static AtomicUsize,
    _local: PhantomData<*mut ()>,
}

impl SampleSlot {
    pub(super) fn reserve(owner: &'static AtomicUsize) -> Self {
        assert_eq!(
            owner.compare_exchange(0, RESERVED, Acquire, Relaxed),
            Ok(0),
            "sample already owned"
        );
        Self {
            owner,
            _local: PhantomData,
        }
    }

    pub(super) fn start(&self) {
        let hart = hart_key();
        assert!(hart != 0 && hart != RESERVED);
        self.owner.store(hart, Release);
    }

    pub(super) fn stop(&self) {
        assert!(
            on_measured_hart(self.owner),
            "sample must finish on its starting CPU"
        );
        self.owner.store(RESERVED, Release);
    }
}

impl Drop for SampleSlot {
    fn drop(&mut self) {
        self.owner.store(0, Release);
    }
}

/// An exclusive wake trace; drop it to cancel the sample.
#[must_use]
pub struct Sample(SampleSlot);

/// Arms one sample from the measured task, which must stay on this CPU.
pub fn arm(wakee: u64) -> Sample {
    assert_ne!(wakee, 0);
    let slot = SampleSlot::reserve(&OWNER_HART);
    READY_IRQ_NS.store(0, Relaxed);
    READY_NS.store(0, Relaxed);
    SCHEDULER_NS.store(0, Relaxed);
    SWITCH_TAIL_NS.store(0, Relaxed);
    WAKEE.store(wakee, Relaxed);
    slot.start();
    Sample(slot)
}

impl Sample {
    /// Stops recording and returns the timer entry, ready enqueue, first
    /// scheduler entry and incoming switch-tail timestamps in nanoseconds.
    /// A zero timestamp denotes an unrecorded event, not a latency of zero.
    pub fn finish(self) -> [u64; 4] {
        self.0.stop();
        [
            READY_IRQ_NS.load(Relaxed),
            READY_NS.load(Relaxed),
            SCHEDULER_NS.load(Relaxed),
            SWITCH_TAIL_NS.load(Relaxed),
        ]
    }
}

/// Delimits the timer handler that can publish the matching ready event.
pub struct TimerIrq(bool);

impl TimerIrq {
    /// Records entry to the timer handler (after architecture trap entry and IRQ dispatch).
    pub fn enter(now_ns: u64) -> Self {
        let active = on_measured_hart(&OWNER_HART);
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
    if !on_measured_hart(&OWNER_HART)
        || WAKEE.load(Relaxed) != thread.as_u64()
        || READY_NS.load(Relaxed) != 0
    {
        return;
    }
    READY_IRQ_NS.store(IRQ_NS.load(Relaxed), Relaxed);
    READY_NS.store(task_runtime::monotonic_now().as_nanos(), Relaxed);
}

#[cfg(all(target_arch = "riscv32", target_os = "none"))]
pub(crate) fn record_scheduler_entry() {
    if on_measured_hart(&OWNER_HART)
        && READY_NS.load(Relaxed) != 0
        && SCHEDULER_NS.load(Relaxed) == 0
    {
        SCHEDULER_NS.store(task_runtime::monotonic_now().as_nanos(), Relaxed);
    }
}

#[cfg(all(target_arch = "riscv32", target_os = "none"))]
pub(crate) fn record_switch_tail(incoming: ThreadId) {
    if on_measured_hart(&OWNER_HART)
        && WAKEE.load(Relaxed) == incoming.as_u64()
        && SCHEDULER_NS.load(Relaxed) != 0
        && SWITCH_TAIL_NS.load(Relaxed) == 0
    {
        SWITCH_TAIL_NS.store(task_runtime::monotonic_now().as_nanos(), Relaxed);
    }
}
