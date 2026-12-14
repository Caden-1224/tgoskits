//! Opt-in observation of the actual IRQ-off idle handoff and its completion.

use core::sync::atomic::{AtomicU64, Ordering};

use ax_task::sync::{IrqSaveGuard, RawSpinLock};

use super::{monotonic_now, with_local_clock_event_mut};

/// Most recently completed idle wait on one CPU.
#[derive(Clone, Copy, Debug)]
pub struct IdleClockEventSample {
    /// Cumulative number of completed waits.
    pub sequence: u64,
    /// Monotonic time just before waiting for an interrupt.
    pub entered_ns: u64,
    /// Monotonic time after interrupt service and before restarting the tick.
    pub exited_ns: u64,
    /// Timer handler entry for the last serviced clockevent in this wait.
    pub irq_entry_ns: Option<u64>,
    /// Physical comparator deadline committed by the local clockevent owner.
    pub armed_deadline_ns: Option<u64>,
    /// Periodic scheduler ticks serviced during the wait.
    pub periodic_ticks: u64,
    /// Clockevents serviced by the scheduler during the wait (not raw IRQs).
    pub clockevents: u64,
}

struct IdleProbe {
    last_wait: RawSpinLock<Option<IdleClockEventSample>>,
    periodic_ticks: AtomicU64,
    clockevents: AtomicU64,
    last_entry_ns: AtomicU64,
}

static PROBES: [IdleProbe; crate::CPU_CAPACITY] = [const {
    IdleProbe {
        last_wait: RawSpinLock::new(None),
        periodic_ticks: AtomicU64::new(0),
        clockevents: AtomicU64::new(0),
        last_entry_ns: AtomicU64::new(0),
    }
}; crate::CPU_CAPACITY];

fn current_probe() -> &'static IdleProbe {
    let _irq = IrqSaveGuard::new();
    // SAFETY: local IRQ exclusion keeps the CPU binding stable during lookup.
    let cpu = unsafe { ax_hal::percpu::with_cpu_pin(ax_hal::percpu::this_cpu_id_pinned) }
        .expect("idle probe requires an initialized CPU");
    &PROBES[cpu]
}

pub(super) fn record_clockevent(periodic: bool, entry_ns: u64) {
    debug_assert!(!ax_cpu::interrupt::irqs_enabled());
    let probe = current_probe();
    probe.last_entry_ns.store(entry_ns, Ordering::Relaxed);
    probe.clockevents.fetch_add(1, Ordering::Relaxed);
    if periodic {
        probe.periodic_ticks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Returns the periodic tick count of the CPU observed by this call.
pub fn local_periodic_scheduler_tick_count() -> u64 {
    current_probe().periodic_ticks.load(Ordering::Relaxed)
}

/// Returns the number of clockevents serviced on the CPU observed by this call.
pub fn local_clockevent_count() -> u64 {
    current_probe().clockevents.load(Ordering::Relaxed)
}

/// Returns the last completed wait on the CPU observed by this call, or
/// `None` before its first wait. This does not change tick policy.
pub fn idle_clockevent_sample() -> Option<IdleClockEventSample> {
    *current_probe().last_wait.lock_irqsave()
}

pub(crate) struct IdleWaitBaseline {
    entered_ns: u64,
    armed_deadline_ns: Option<u64>,
    periodic_ticks: u64,
    clockevents: u64,
}

pub(crate) fn begin_idle_wait() -> IdleWaitBaseline {
    let probe = current_probe();
    let armed_deadline_ns = with_local_clock_event_mut(|event| {
        event.armed_deadline().map(|deadline| deadline.as_nanos())
    });
    IdleWaitBaseline {
        entered_ns: monotonic_now().as_nanos(),
        armed_deadline_ns,
        periodic_ticks: probe.periodic_ticks.load(Ordering::Relaxed),
        clockevents: probe.clockevents.load(Ordering::Relaxed),
    }
}

pub(crate) fn finish_idle_wait(baseline: IdleWaitBaseline) {
    let exited_ns = monotonic_now().as_nanos();
    let probe = current_probe();
    let periodic_ticks = probe.periodic_ticks.load(Ordering::Relaxed) - baseline.periodic_ticks;
    let clockevents = probe.clockevents.load(Ordering::Relaxed) - baseline.clockevents;
    let mut last_wait = probe.last_wait.lock_irqsave();
    let sequence = last_wait.map_or(1, |last| last.sequence + 1);
    *last_wait = Some(IdleClockEventSample {
        sequence,
        entered_ns: baseline.entered_ns,
        exited_ns,
        irq_entry_ns: (clockevents != 0).then(|| probe.last_entry_ns.load(Ordering::Relaxed)),
        armed_deadline_ns: baseline.armed_deadline_ns,
        periodic_ticks,
        clockevents,
    });
}
