//! Opt-in observation of the actual IRQ-off idle handoff and its completion.

use ax_task::sync::RawSpinLock;

use super::{monotonic_now, periodic_scheduler_tick_count, with_local_clock_event_mut};
use crate::thread::scheduler_events::timer_irq_count;

/// Most recently completed idle wait on a single-CPU runtime.
#[derive(Clone, Copy, Debug)]
pub struct IdleClockEventSample {
    /// Cumulative number of completed waits.
    pub sequence: u64,
    /// Monotonic time just before waiting for an interrupt.
    pub entered_ns: u64,
    /// Monotonic time after interrupt service and before restarting the tick.
    pub exited_ns: u64,
    /// Physical comparator deadline committed by the local clockevent owner.
    pub armed_deadline_ns: Option<u64>,
    /// Periodic scheduler ticks serviced during the wait.
    pub periodic_ticks: u64,
    /// Clockevents serviced by the scheduler during the wait (not raw IRQs).
    pub clockevents: u64,
}

static LAST_WAIT: RawSpinLock<Option<IdleClockEventSample>> = RawSpinLock::new(None);

/// Returns the last completed idle wait, or `None` before the first wait or
/// on a multi-CPU runtime. The observation is passive; it does not change tick policy.
pub fn idle_clockevent_sample() -> Option<IdleClockEventSample> {
    *LAST_WAIT.lock_irqsave()
}

pub(crate) struct IdleWaitBaseline {
    entered_ns: u64,
    armed_deadline_ns: Option<u64>,
    periodic_ticks: u64,
    clockevents: u64,
}

pub(crate) fn begin_idle_wait() -> Option<IdleWaitBaseline> {
    if crate::CPU_CAPACITY != 1 {
        return None;
    }
    let armed_deadline_ns = with_local_clock_event_mut(|event| {
        event.armed_deadline().map(|deadline| deadline.as_nanos())
    });
    Some(IdleWaitBaseline {
        entered_ns: monotonic_now().as_nanos(),
        armed_deadline_ns,
        periodic_ticks: periodic_scheduler_tick_count().expect("probe enables tick counting"),
        clockevents: timer_irq_count(),
    })
}

pub(crate) fn finish_idle_wait(baseline: Option<IdleWaitBaseline>) {
    if let Some(baseline) = baseline {
        let exited_ns = monotonic_now().as_nanos();
        let periodic_ticks = periodic_scheduler_tick_count().expect("probe enables tick counting")
            - baseline.periodic_ticks;
        let clockevents = timer_irq_count() - baseline.clockevents;
        let mut last_wait = LAST_WAIT.lock_irqsave();
        let sequence = last_wait.map_or(1, |last| last.sequence + 1);
        *last_wait = Some(IdleClockEventSample {
            sequence,
            entered_ns: baseline.entered_ns,
            exited_ns,
            armed_deadline_ns: baseline.armed_deadline_ns,
            periodic_ticks,
            clockevents,
        });
    }
}
