//! Bounded cycle maxima for one profiling sleep on an RV32 machine-mode CPU.

use core::{
    arch::asm,
    sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
};

use super::wake_latency::{SampleSlot, on_measured_hart};

static OWNER_HART: AtomicUsize = AtomicUsize::new(0);
static LOCKS: AtomicU32 = AtomicU32::new(0);
static CONTENDED: AtomicU32 = AtomicU32::new(0);
static WAIT_MAX: AtomicU32 = AtomicU32::new(0);
static HOLD_MAX: AtomicU32 = AtomicU32::new(0);
static TASK_IRQ_START: AtomicU32 = AtomicU32::new(0);
static TASK_IRQ_MAX: AtomicU32 = AtomicU32::new(0);
static HARD_IRQ_DEPTH: AtomicU32 = AtomicU32::new(0);
static HARD_IRQ_START: AtomicU32 = AtomicU32::new(0);
static HARD_IRQ_MAX: AtomicU32 = AtomicU32::new(0);

/// Per-sleep ticket counts and non-additive cycle maxima.
#[derive(Clone, Copy, Default)]
pub struct LockTiming {
    /// Number of successful ticket acquisitions observed through release.
    pub locks: u32,
    /// Acquisitions whose first owner check found an outstanding ticket.
    pub contended: u32,
    /// Longest ticket acquisition in `mcycle`, including uncontended bookkeeping.
    pub wait_max: u32,
    /// Longest interval from ticket acquisition to release in `mcycle`.
    pub hold_max: u32,
    /// Longest observed task-context IRQ-mask window in `mcycle`.
    pub task_irq_max: u32,
    /// Longest outer common hard-IRQ dispatch window in `mcycle`.
    pub hard_irq_max: u32,
}

/// Exclusive lock timing for one sleep; drop it to cancel.
#[must_use]
pub struct Sample(SampleSlot);

/// Enables cycle recording for one sleep. The caller must stay on this CPU
/// with `mcycle` enabled.
pub fn arm() -> Sample {
    let slot = SampleSlot::reserve(&OWNER_HART);
    for counter in [
        &LOCKS,
        &CONTENDED,
        &WAIT_MAX,
        &HOLD_MAX,
        &TASK_IRQ_START,
        &TASK_IRQ_MAX,
        &HARD_IRQ_START,
        &HARD_IRQ_MAX,
    ] {
        counter.store(0, Relaxed);
    }
    slot.start();
    Sample(slot)
}

impl Sample {
    /// Stops recording and returns the sample, without sorting or printing.
    pub fn finish(self) -> LockTiming {
        self.0.stop();
        LockTiming {
            locks: LOCKS.load(Relaxed),
            contended: CONTENDED.load(Relaxed),
            wait_max: WAIT_MAX.load(Relaxed),
            hold_max: HOLD_MAX.load(Relaxed),
            task_irq_max: TASK_IRQ_MAX.load(Relaxed),
            hard_irq_max: HARD_IRQ_MAX.load(Relaxed),
        }
    }
}

fn cycle() -> u32 {
    let value;
    // SAFETY: only the RV32 M-mode probe enables recording. Reading mcycle
    // neither takes a lock nor changes the interrupt mask.
    unsafe { asm!("csrr {value}, mcycle", value = out(reg) value, options(nostack)) };
    value
}

pub(crate) fn before_lock() -> Option<u32> {
    on_measured_hart(&OWNER_HART).then(cycle)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HeldTicket {
    start: u32,
    wait: u32,
    contended: bool,
}

impl HeldTicket {
    pub(crate) fn acquired(start: Option<u32>, contended: bool) -> Option<Self> {
        let wait_start = start?;
        let start = cycle();
        Some(Self {
            start,
            wait: start.wrapping_sub(wait_start),
            contended,
        })
    }

    pub(crate) fn release(self, unlock: impl FnOnce()) {
        let hold = cycle().wrapping_sub(self.start);
        unlock();
        LOCKS.fetch_add(1, Relaxed);
        CONTENDED.fetch_add(u32::from(self.contended), Relaxed);
        WAIT_MAX.fetch_max(self.wait, Relaxed);
        HOLD_MAX.fetch_max(hold, Relaxed);
    }
}

fn begin(start: &AtomicU32) {
    if on_measured_hart(&OWNER_HART) {
        // Zero is the inactive sentinel. The low-bit rounding costs at most one cycle.
        start.store(cycle() | 1, Relaxed);
    }
}

fn end(start: &AtomicU32, max: &AtomicU32) {
    if on_measured_hart(&OWNER_HART) {
        let start = start.swap(0, Relaxed);
        if start != 0 {
            max.fetch_max((cycle() | 1).wrapping_sub(start), Relaxed);
        }
    }
}

/// Starts a measured outer task-context IRQ mask, after disabling IRQs.
pub fn task_irq_begin() {
    begin(&TASK_IRQ_START);
}

/// Ends a measured task-context window, immediately before IRQ restoration.
pub fn task_irq_end() {
    end(&TASK_IRQ_START, &TASK_IRQ_MAX);
}

/// Starts outer hard-IRQ accounting, after the architecture's trap entry.
pub fn hard_irq_begin() {
    if on_measured_hart(&OWNER_HART) && HARD_IRQ_DEPTH.fetch_add(1, Relaxed) == 0 {
        begin(&HARD_IRQ_START);
    }
}

/// Ends outer hard-IRQ accounting, before return-to-scheduler processing.
pub fn hard_irq_end() {
    if on_measured_hart(&OWNER_HART) && HARD_IRQ_DEPTH.fetch_sub(1, Relaxed) == 1 {
        end(&HARD_IRQ_START, &HARD_IRQ_MAX);
    }
}
