//! Task-context one-shot and periodic software timers.
//!
//! Expiry work runs in the owner CPU's `ktimers/%u` service task, not in hard
//! IRQ context and not under this module's state lock. A callback may therefore
//! call any [`SoftwareTimer`] method, including [`SoftwareTimer::stop`] and
//! [`SoftwareTimer::reset`] on the timer that invoked it.

use alloc::{boxed::Box, sync::Arc};
use core::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use crate::{
    runtime::{lock::PreemptTicketLock, task_runtime},
    thread::TaskError,
    time::{
        MonotonicDeadline, MonotonicInstant,
        queue::{
            KernelTimerAction, KernelTimerCancelOutcome, KernelTimerHandle,
            RestartableKernelTimerCallback,
        },
        registration::{cancel_kernel_timer, register_restartable_kernel_timer},
    },
};

/// Callback invoked by a software timer in `ktimers/%u` task context.
///
/// The callback must return promptly: blocking the service task delays every
/// other software timer on the same CPU. It is never invoked in hard IRQ
/// context or while the timer's internal state lock is held.
pub type SoftwareTimerCallback = Arc<dyn Fn() + Send + Sync + 'static>;

static NEXT_ARM_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug)]
enum Mode {
    OneShot { delay: Duration },
    Periodic { period: Duration },
}

#[derive(Clone)]
struct TimerState {
    mode: Option<Mode>,
    callback: Option<SoftwareTimerCallback>,
    active: bool,
    arm_id: u64,
    handle: Option<KernelTimerHandle>,
    deadline: Option<MonotonicDeadline>,
}

impl TimerState {
    const fn new() -> Self {
        Self {
            mode: None,
            callback: None,
            active: false,
            arm_id: 0,
            handle: None,
            deadline: None,
        }
    }
}

type ArmBackend =
    fn(MonotonicDeadline, RestartableKernelTimerCallback) -> Result<KernelTimerHandle, TaskError>;
type CancelBackend = fn(KernelTimerHandle) -> Result<KernelTimerCancelOutcome, TaskError>;

struct Inner {
    state: PreemptTicketLock<TimerState>,
    arm_backend: ArmBackend,
    cancel_backend: CancelBackend,
}

/// A shareable one-shot or periodic software timer.
///
/// Clones refer to the same registration. Dropping the last clone does not
/// cancel the timer; call [`Self::stop`] first when no expiry should remain.
/// Operations on one timer are expected to be serialized by the caller.
#[derive(Clone)]
pub struct SoftwareTimer {
    inner: Arc<Inner>,
}

impl core::fmt::Debug for SoftwareTimer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let state = self.inner.state.lock();
        f.debug_struct("SoftwareTimer")
            .field("mode", &state.mode)
            .field("active", &state.active)
            .field("deadline", &state.deadline)
            .finish_non_exhaustive()
    }
}

impl SoftwareTimer {
    /// Creates a stopped timer without an attached callback.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                state: PreemptTicketLock::new(TimerState::new()),
                arm_backend: register_restartable_kernel_timer,
                cancel_backend: cancel_kernel_timer,
            }),
        }
    }

    /// Starts or replaces this timer as a one-shot expiry after `delay`.
    ///
    /// A zero delay is valid and expires as soon as the service task runs. Any
    /// previous arm is cancelled first; if it is already executing, that
    /// callback may finish but cannot rearm or invoke the new callback.
    ///
    /// # Errors
    ///
    /// Returns the runtime registration error, including a non-task context or
    /// exhausted timer capacity. On registration failure the timer is stopped.
    pub fn start_once(
        &self,
        delay: Duration,
        callback: SoftwareTimerCallback,
    ) -> Result<(), TaskError> {
        let now = task_runtime::monotonic_now();
        self.inner.replace(now, Mode::OneShot { delay }, callback)
    }

    /// Starts or replaces this timer as a periodic expiry every `period`.
    ///
    /// The first expiry is one period after this call. Each following nominal
    /// deadline is one period after the previous nominal expiry; if a callback
    /// overruns its period, missed expiries are coalesced instead of invoking
    /// the callback once per elapsed period.
    ///
    /// # Errors
    ///
    /// Returns [`TaskError::InvalidConfiguration`] for a zero period, or the
    /// runtime registration error. On registration failure the timer is stopped.
    pub fn start_periodic(
        &self,
        period: Duration,
        callback: SoftwareTimerCallback,
    ) -> Result<(), TaskError> {
        if period == Duration::ZERO {
            return Err(TaskError::InvalidConfiguration);
        }
        let now = task_runtime::monotonic_now();
        self.inner.replace(now, Mode::Periodic { period }, callback)
    }

    /// Stops the active arm and returns whether there was one.
    ///
    /// The callback and configured mode are retained, so [`Self::reset`] can
    /// restart the timer. A callback already executing is allowed to finish but
    /// is prevented from rearming; calling this from that callback returns
    /// `Ok(true)` because the arm was still active when it ran.
    ///
    /// # Errors
    ///
    /// Returns the runtime cancellation error. The logical timer is stopped
    /// even if the old registration only becomes inert at its next expiry.
    pub fn stop(&self) -> Result<bool, TaskError> {
        let handle = {
            let mut state = self.inner.state.lock();
            if !state.active {
                return Ok(false);
            }
            state.active = false;
            state.deadline = None;
            state.handle.take()
        };
        match handle {
            Some(handle) => (self.inner.cancel_backend)(handle).map(|_| true),
            None => Ok(true),
        }
    }

    /// Restarts the retained mode and callback relative to the current time.
    ///
    /// A reset while the old callback is executing cancels that arm and starts
    /// a new registration; the old callback cannot rearm it.
    ///
    /// # Errors
    ///
    /// Returns [`TaskError::InvalidConfiguration`] if the timer was never
    /// started, or the runtime registration error.
    pub fn reset(&self) -> Result<(), TaskError> {
        let (mode, callback) = {
            let state = self.inner.state.lock();
            (
                state.mode.ok_or(TaskError::InvalidConfiguration)?,
                state
                    .callback
                    .clone()
                    .ok_or(TaskError::InvalidConfiguration)?,
            )
        };
        let now = task_runtime::monotonic_now();
        self.inner.replace(now, mode, callback)
    }

    /// Reports whether this timer currently has a queued or executing arm.
    pub fn is_active(&self) -> bool {
        self.inner.state.lock().active
    }

    /// Returns the current absolute nominal deadline, if armed.
    pub fn deadline(&self) -> Option<MonotonicDeadline> {
        self.inner.state.lock().deadline
    }
}

impl Default for SoftwareTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Inner {
    fn replace(
        self: &Arc<Self>,
        now: MonotonicInstant,
        mode: Mode,
        callback: SoftwareTimerCallback,
    ) -> Result<(), TaskError> {
        let deadline = match mode {
            Mode::OneShot { delay } => now.deadline_after(delay),
            Mode::Periodic { period } => now.deadline_after(period),
        };
        let arm_id = NEXT_ARM_ID.fetch_add(1, Ordering::Relaxed);
        let callback_for_service = Arc::clone(self);
        let service_callback: RestartableKernelTimerCallback =
            Box::new(move |expired_at| callback_for_service.expire(arm_id, expired_at));

        let old = {
            let mut state = self.state.lock();
            state.active = false;
            state.deadline = None;
            state.handle.take()
        };
        if let Some(old) = old {
            (self.cancel_backend)(old)?;
        }

        let handle = (self.arm_backend)(deadline, service_callback)?;
        let mut state = self.state.lock();
        state.mode = Some(mode);
        state.callback = Some(callback);
        state.active = true;
        state.arm_id = arm_id;
        state.handle = Some(handle);
        state.deadline = Some(deadline);
        Ok(())
    }

    fn expire(self: &Arc<Self>, arm_id: u64, expired_at: MonotonicInstant) -> KernelTimerAction {
        let (callback, next) = {
            let mut state = self.state.lock();
            if !state.active || state.arm_id != arm_id {
                return KernelTimerAction::Complete;
            }
            let Some(callback) = state.callback.clone() else {
                state.active = false;
                state.handle = None;
                state.deadline = None;
                return KernelTimerAction::Complete;
            };
            match state.mode {
                Some(Mode::OneShot { .. }) => (callback, None),
                Some(Mode::Periodic { period }) => {
                    let provisional = match state.deadline {
                        Some(previous) => previous.deadline_after(period),
                        None => expired_at.deadline_after(period),
                    };
                    state.deadline = Some(provisional);
                    (callback, Some((provisional, period)))
                }
                None => {
                    state.active = false;
                    state.handle = None;
                    state.deadline = None;
                    return KernelTimerAction::Complete;
                }
            }
        };

        callback();

        let mut state = self.state.lock();
        if let Some((provisional, period)) = next {
            if state.active && state.arm_id == arm_id && state.deadline == Some(provisional) {
                let now = task_runtime::monotonic_now();
                let next = if now.reached(provisional) {
                    now.deadline_after(period)
                } else {
                    provisional
                };
                state.deadline = Some(next);
                return KernelTimerAction::Rearm(next);
            }
            return KernelTimerAction::Complete;
        }
        if state.active && state.arm_id == arm_id {
            state.active = false;
            state.handle = None;
            state.deadline = None;
        }
        KernelTimerAction::Complete
    }
}

#[cfg(all(test, feature = "host-test"))]
mod tests {
    use core::num::NonZeroU64;
    use std::{
        sync::{
            Arc, Mutex, MutexGuard,
            atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        },
        vec::Vec,
    };

    use super::*;
    use crate::{sched::CpuId, testing, thread::current::current_thread_handle};

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static ARMED: Mutex<Vec<Slot>> = Mutex::new(Vec::new());
    static NEXT_TEST_HANDLE: AtomicU64 = AtomicU64::new(1);
    static NEXT_TEST_CLOCK: AtomicU64 = AtomicU64::new(1);

    struct Slot {
        identity: u64,
        callback: Option<RestartableKernelTimerCallback>,
    }

    fn test_lock() -> MutexGuard<'static, ()> {
        let guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ARMED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        testing::init_current_thread(crate::sched::SchedulePolicy::default())
            .expect("host-test scheduler context");
        guard
    }

    fn fake_arm(
        _deadline: MonotonicDeadline,
        callback: RestartableKernelTimerCallback,
    ) -> Result<KernelTimerHandle, TaskError> {
        if !callback_allowed() {
            return Err(TaskError::TimerCapacity);
        }
        let identity = NEXT_TEST_HANDLE.fetch_add(1, Ordering::Relaxed);
        ARMED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Slot {
                identity,
                callback: Some(callback),
            });
        Ok(KernelTimerHandle::new(
            CpuId::new(0),
            NonZeroU64::new(identity).expect("test handle identity is non-zero"),
        ))
    }

    fn fake_cancel(handle: KernelTimerHandle) -> Result<KernelTimerCancelOutcome, TaskError> {
        let mut armed = ARMED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = armed
            .iter_mut()
            .find(|slot| slot.identity == handle.identity().get())
        {
            slot.callback = None;
        }
        Ok(KernelTimerCancelOutcome::Cancelled)
    }

    std::thread_local! {
        static ALLOW_ARM: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    }

    fn callback_allowed() -> bool {
        ALLOW_ARM.with(std::cell::Cell::get)
    }

    fn reject_next_arm() {
        ALLOW_ARM.with(|cell| cell.set(false));
    }

    fn timer_with_backend() -> SoftwareTimer {
        ALLOW_ARM.with(|cell| cell.set(true));
        SoftwareTimer {
            inner: Arc::new(Inner {
                state: PreemptTicketLock::new(TimerState::new()),
                arm_backend: fake_arm,
                cancel_backend: fake_cancel,
            }),
        }
    }

    fn fire(index: usize, now_ns: u64) -> KernelTimerAction {
        let mut callback = {
            let mut armed = ARMED
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            armed[index]
                .callback
                .take()
                .expect("test slot holds a callback")
        };
        let action =
            callback(MonotonicInstant::from_nanos(now_ns).expect("test instant is representable"));
        if action == KernelTimerAction::Complete {
            return action;
        }
        let mut armed = ARMED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        armed[index].callback = Some(callback);
        action
    }

    fn armed_callbacks() -> usize {
        ARMED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|slot| slot.callback.is_some())
            .count()
    }

    fn clock(start_ns: u64) -> Arc<AtomicU64> {
        let clock = Arc::new(AtomicU64::new(start_ns));
        NEXT_TEST_CLOCK.fetch_add(1, Ordering::Relaxed);
        clock
    }

    #[test]
    fn one_shot_fires_exactly_once_and_does_not_rearm() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now, || {
            let timer = timer_with_backend();
            let calls = Arc::new(AtomicUsize::new(0));
            let callback_calls = Arc::clone(&calls);
            timer
                .start_once(
                    Duration::from_nanos(100),
                    Arc::new(move || {
                        callback_calls.fetch_add(1, Ordering::Relaxed);
                    }),
                )
                .expect("one-shot registration");
            assert!(timer.is_active());
            assert_eq!(
                timer.deadline().map(MonotonicDeadline::as_nanos),
                Some(1_100)
            );
            assert_eq!(fire(0, 1_100), KernelTimerAction::Complete);
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            assert!(!timer.is_active());
            assert_eq!(timer.deadline(), None);
            assert_eq!(armed_callbacks(), 0);
        });
    }

    #[test]
    fn periodic_rearms_and_coalesces_missed_periods() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now.clone(), || {
            let timer = timer_with_backend();
            let calls = Arc::new(AtomicUsize::new(0));
            let callback_calls = Arc::clone(&calls);
            timer
                .start_periodic(
                    Duration::from_nanos(10),
                    Arc::new(move || {
                        callback_calls.fetch_add(1, Ordering::Relaxed);
                    }),
                )
                .expect("periodic registration");
            assert_eq!(
                fire(0, 1_010),
                KernelTimerAction::Rearm(MonotonicDeadline::from_nanos(1_020).expect("deadline"))
            );
            assert_eq!(
                fire(0, 1_020),
                KernelTimerAction::Rearm(MonotonicDeadline::from_nanos(1_030).expect("deadline"))
            );
            assert_eq!(calls.load(Ordering::Relaxed), 2);
            assert!(timer.is_active());

            // The service task is late: the next expiry is anchored to now
            // instead of replaying every missed nominal period.
            now.store(1_200, Ordering::Release);
            assert_eq!(
                fire(0, 1_030),
                KernelTimerAction::Rearm(MonotonicDeadline::from_nanos(1_210).expect("deadline"))
            );
            assert_eq!(calls.load(Ordering::Relaxed), 3);
        });
    }

    #[test]
    fn stop_suppresses_rearm_after_the_callback_has_started() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now, || {
            let timer = timer_with_backend();
            let calls = Arc::new(AtomicUsize::new(0));
            let callback_calls = Arc::clone(&calls);
            let stop_timer = timer.clone();
            let stopped = Arc::new(AtomicBool::new(false));
            let callback_stopped = Arc::clone(&stopped);
            timer
                .start_periodic(
                    Duration::from_nanos(10),
                    Arc::new(move || {
                        callback_calls.fetch_add(1, Ordering::Relaxed);
                        callback_stopped.store(true, Ordering::Relaxed);
                        assert_eq!(stop_timer.stop(), Ok(true));
                    }),
                )
                .expect("periodic registration");
            assert_eq!(fire(0, 1_010), KernelTimerAction::Complete);
            assert!(stopped.load(Ordering::Relaxed));
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            assert!(!timer.is_active());
            assert_eq!(armed_callbacks(), 0);
        });
    }

    #[test]
    fn reset_inside_callback_discards_the_old_arm() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now, || {
            let timer = timer_with_backend();
            let calls = Arc::new(AtomicUsize::new(0));
            let callback_calls = Arc::clone(&calls);
            let reset_timer = timer.clone();
            timer
                .start_periodic(
                    Duration::from_nanos(10),
                    Arc::new(move || {
                        let call = callback_calls.fetch_add(1, Ordering::Relaxed);
                        if call == 0 {
                            reset_timer.reset().expect("reset inside callback");
                        }
                    }),
                )
                .expect("periodic registration");
            assert_eq!(fire(0, 1_010), KernelTimerAction::Complete);
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            assert!(timer.is_active());
            assert_eq!(armed_callbacks(), 1);
            assert_eq!(
                fire(1, 1_020),
                KernelTimerAction::Rearm(MonotonicDeadline::from_nanos(1_020).expect("deadline"))
            );
            assert_eq!(calls.load(Ordering::Relaxed), 2);
        });
    }

    #[test]
    fn periodic_rearm_uses_previous_deadline_and_never_returns_a_past_deadline() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now.clone(), || {
            let timer = timer_with_backend();
            let callback_clock = Arc::clone(&now);
            timer
                .start_periodic(
                    Duration::from_nanos(10),
                    Arc::new(move || {
                        // Simulate a callback that overruns several periods.
                        callback_clock.store(1_085, Ordering::Release);
                    }),
                )
                .expect("periodic registration");
            assert_eq!(
                fire(0, 1_010),
                KernelTimerAction::Rearm(MonotonicDeadline::from_nanos(1_095).expect("deadline"))
            );
        });
    }

    #[test]
    fn one_shot_callback_can_stop_and_sees_an_active_arm() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now, || {
            let timer = timer_with_backend();
            let stop_timer = timer.clone();
            timer
                .start_once(
                    Duration::from_nanos(10),
                    Arc::new(move || {
                        assert!(stop_timer.is_active());
                        assert_eq!(stop_timer.stop(), Ok(true));
                    }),
                )
                .expect("one-shot registration");
            assert_eq!(fire(0, 1_010), KernelTimerAction::Complete);
            assert!(!timer.is_active());
            assert_eq!(armed_callbacks(), 0);
        });
    }

    #[test]
    fn stop_and_reset_require_a_configured_timer() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now, || {
            let timer = timer_with_backend();
            assert_eq!(timer.stop(), Ok(false));
            assert_eq!(timer.reset(), Err(TaskError::InvalidConfiguration));
            assert_eq!(
                timer.start_periodic(Duration::ZERO, Arc::new(|| {})),
                Err(TaskError::InvalidConfiguration)
            );
        });
    }

    #[test]
    fn failed_replacement_leaves_the_timer_stopped() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now, || {
            let timer = timer_with_backend();
            timer
                .start_once(Duration::from_nanos(100), Arc::new(|| {}))
                .expect("initial registration");
            reject_next_arm();
            assert_eq!(
                timer.start_once(Duration::from_nanos(200), Arc::new(|| {})),
                Err(TaskError::TimerCapacity)
            );
            assert!(!timer.is_active());
            assert_eq!(timer.deadline(), None);
        });
    }

    #[test]
    fn callback_should_not_run_in_an_irq_context() {
        let _serial = test_lock();
        let now = clock(1_000);
        testing::with_monotonic_clock(now, || {
            let timer = timer_with_backend();
            let in_task = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&in_task);
            timer
                .start_once(
                    Duration::from_nanos(1),
                    Arc::new(move || {
                        seen.store(
                            current_thread_handle().is_ok()
                                && !crate::runtime::task_runtime::in_hard_irq(),
                            Ordering::Release,
                        );
                    }),
                )
                .expect("one-shot registration");
            assert_eq!(fire(0, 1_001), KernelTimerAction::Complete);
            assert!(in_task.load(Ordering::Acquire));
        });
    }
}
