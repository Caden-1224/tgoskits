//! Native threads.

mod multi;
use core::num::NonZero;

use ax_api::task as api;
pub use ax_api::task::{AxCpuMask, AxSchedPolicy as SchedPolicy, RtPriority, SchedulePolicy};
pub use multi::*;

/// Sets the current thread's base scheduling policy.
///
/// Accepts both the application-facing and native scheduler policy types.
pub fn set_current_policy<P>(policy: P) -> crate::StdResult
where
    P: TryInto<SchedulePolicy>,
    crate::StdError: From<P::Error>,
{
    api::ax_set_current_policy(policy.try_into()?)?;
    Ok(())
}

/// Updates the reservation of the current thread while it runs under Deadline policy.
pub fn set_current_deadline(
    runtime_ns: u64,
    deadline_ns: u64,
    period_ns: u64,
    flags: u32,
) -> crate::StdResult {
    api::ax_set_current_deadline(runtime_ns, deadline_ns, period_ns, flags)?;
    Ok(())
}

/// Returns the current thread's base scheduling policy.
pub fn get_current_policy() -> crate::StdResult<SchedPolicy> {
    Ok(api::ax_get_current_policy()?)
}

/// Current thread gives up the CPU time voluntarily, and switches to another
/// ready thread.
#[track_caller]
pub fn yield_now() {
    api::ax_yield_now();
}

/// Exits the current thread.
#[track_caller]
pub fn exit(exit_code: i32) -> ! {
    api::ax_exit(exit_code);
}

/// Current thread is going to sleep for the given duration.
#[track_caller]
pub fn sleep(dur: core::time::Duration) {
    sleep_until(ax_api::time::ax_monotonic_time() + dur);
}

/// Current thread is going to sleep, it will be woken up at the given deadline.
/// The deadline is measured against the monotonic clock.
#[track_caller]
pub fn sleep_until(deadline: ax_api::time::AxTimeValue) {
    api::ax_sleep_until(deadline).expect("invalid sleep deadline or scheduler context");
}

/// Returns an estimate of the default amount of parallelism a program should use.
///
/// Here we directly return the number of available logical CPUs, representing
/// the theoretical maximum parallelism.
pub fn available_parallelism() -> crate::StdResult<NonZero<usize>> {
    NonZero::new(ax_api::sys::ax_get_cpu_num()).ok_or(crate::StdError::NoAvailableCpu)
}
