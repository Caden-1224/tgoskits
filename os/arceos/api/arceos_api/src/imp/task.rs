#[track_caller]
pub fn ax_sleep_until(deadline: crate::time::AxTimeValue) -> crate::ApiResult<bool> {
    let deadline = u64::try_from(deadline.as_nanos())
        .ok()
        .and_then(ax_runtime::task::time::MonotonicDeadline::from_nanos)
        .ok_or(crate::ApiError::InvalidInput)?;
    Ok(ax_runtime::task::thread::current::try_sleep_until(
        deadline,
    )?)
}

#[track_caller]
pub fn ax_yield_now() {
    if let Err(error) = ax_runtime::task::thread::current::yield_current_cpu() {
        panic!("ax_yield_now failed at a scheduler safe point: {error}");
    }
}

#[track_caller]
pub fn ax_exit(exit_code: i32) -> ! {
    ax_runtime::thread::exit_current(exit_code);
}

cfg_task! {
    use core::time::Duration;
    pub use ax_runtime::task::sched::{RtPriority, SchedulePolicy};
    use ax_runtime::task::sched::{CpuId, CpuSet, DeadlineFlags, DeadlinePolicy, FairMode, Nice};

    /// Application-facing scheduling policy.
    ///
    /// Fair uses Normal-mode Linux nice values in `-20..=19`. Fifo and
    /// RoundRobin use POSIX real-time priorities in `1..=99`, where larger
    /// values run first. RoundRobin's `quantum_ms` must be non-zero.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum AxSchedPolicy {
        /// EEVDF fair scheduling in Normal mode with a Linux nice value.
        Fair {
            /// Nice value in `-20..=19`.
            nice: i8,
        },
        /// First-in/first-out fixed-priority scheduling.
        Fifo {
            /// Real-time priority in `1..=99`.
            priority: u8,
        },
        /// Fixed-priority round-robin scheduling.
        RoundRobin {
            /// Real-time priority in `1..=99`.
            priority: u8,
            /// Per-dispatch time slice in milliseconds; must be non-zero.
            quantum_ms: u64,
        },
        /// Earliest-deadline-first scheduling with CBS accounting.
        Deadline {
            /// Reserved runtime per period in nanoseconds; must be non-zero.
            runtime_ns: u64,
            /// Relative deadline in nanoseconds; `runtime_ns <= deadline_ns`.
            deadline_ns: u64,
            /// Replenishment period in nanoseconds; `deadline_ns <= period_ns`.
            period_ns: u64,
            /// Linux SCHED_DEADLINE behavior flags.
            flags: u32,
        },
    }

    fn deadline_policy_from_parts(
        runtime_ns: u64,
        deadline_ns: u64,
        period_ns: u64,
        flags: u32,
    ) -> Result<SchedulePolicy, crate::ApiError> {
        let flags =
            DeadlineFlags::from_bits(flags).map_err(|_| crate::ApiError::InvalidInput)?;
        let deadline = DeadlinePolicy::new(runtime_ns, deadline_ns, period_ns, flags)
            .map_err(|_| crate::ApiError::InvalidInput)?;
        Ok(SchedulePolicy::deadline(deadline))
    }

    fn deadline_policy_for_current(
        current: SchedulePolicy,
        runtime_ns: u64,
        deadline_ns: u64,
        period_ns: u64,
        flags: u32,
    ) -> Result<SchedulePolicy, crate::ApiError> {
        if !matches!(current, SchedulePolicy::Deadline(_)) {
            return Err(crate::ApiError::OperationNotSupported);
        }
        deadline_policy_from_parts(runtime_ns, deadline_ns, period_ns, flags)
    }

    fn policy_from_ax(policy: AxSchedPolicy) -> Result<SchedulePolicy, crate::ApiError> {
        match policy {
            AxSchedPolicy::Fair { nice } => Ok(SchedulePolicy::fair(
                Nice::new(nice).map_err(|_| crate::ApiError::InvalidInput)?,
                FairMode::Normal,
            )),
            AxSchedPolicy::Fifo { priority } => Ok(SchedulePolicy::fifo(
                RtPriority::new(priority).map_err(|_| crate::ApiError::InvalidInput)?,
            )),
            AxSchedPolicy::RoundRobin {
                priority,
                quantum_ms,
            } => {
                let priority =
                    RtPriority::new(priority).map_err(|_| crate::ApiError::InvalidInput)?;
                let quantum_ns = quantum_ms
                    .checked_mul(1_000_000)
                    .ok_or(crate::ApiError::InvalidInput)?;
                SchedulePolicy::round_robin_with_quantum(priority, quantum_ns)
                    .map_err(|_| crate::ApiError::InvalidInput)
            }
            AxSchedPolicy::Deadline {
                runtime_ns,
                deadline_ns,
                period_ns,
                flags,
            } => deadline_policy_from_parts(runtime_ns, deadline_ns, period_ns, flags),
        }
    }

    fn policy_to_ax(policy: SchedulePolicy) -> Result<AxSchedPolicy, crate::ApiError> {
        match policy {
            SchedulePolicy::Fair {
                nice,
                mode: FairMode::Normal,
            } => Ok(AxSchedPolicy::Fair { nice: nice.get() }),
            SchedulePolicy::Fair { .. } | SchedulePolicy::KernelStop => {
                Err(crate::ApiError::OperationNotSupported)
            }
            SchedulePolicy::Fifo { priority } => {
                Ok(AxSchedPolicy::Fifo { priority: priority.get() })
            }
            SchedulePolicy::RoundRobin {
                priority,
                quantum_ns,
            } => {
                if !quantum_ns.is_multiple_of(1_000_000) {
                    return Err(crate::ApiError::OperationNotSupported);
                }
                Ok(AxSchedPolicy::RoundRobin {
                    priority: priority.get(),
                    quantum_ms: quantum_ns / 1_000_000,
                })
            }
            SchedulePolicy::Deadline(deadline) => Ok(AxSchedPolicy::Deadline {
                runtime_ns: deadline.runtime_ns(),
                deadline_ns: deadline.deadline_ns(),
                period_ns: deadline.period_ns(),
                flags: deadline.flags().bits(),
            }),
        }
    }

    impl TryFrom<AxSchedPolicy> for SchedulePolicy {
        type Error = crate::ApiError;

        fn try_from(policy: AxSchedPolicy) -> Result<Self, Self::Error> {
            policy_from_ax(policy)
        }
    }

    /// A handle to a task.
    pub struct AxTaskHandle {
        inner: ax_runtime::task::thread::ThreadHandle,
        id: u64,
    }

    impl AxTaskHandle {
        /// Returns the task ID.
        pub fn id(&self) -> u64 {
            self.id
        }

        fn from_thread(inner: ax_runtime::task::thread::ThreadHandle) -> Self {
            Self {
                id: inner.id().as_u64(),
                inner,
            }
        }
    }

    /// A mask to specify the CPU affinity.
    pub type AxCpuMask = ax_cpumask::CpuMask<{ ax_runtime::CPU_CAPACITY }>;

    pub use {ax_runtime::task::sync::MutexBackend};

    /// A handle to a wait queue.
    ///
    /// A wait queue is used to store sleeping tasks waiting for a certain event
    /// to happen.
    pub struct AxWaitQueueHandle(ax_runtime::task::sync::WaitQueue);

    impl AxWaitQueueHandle {
        /// Creates a new empty wait queue.
        pub const fn new() -> Self {
            Self(ax_runtime::task::sync::WaitQueue::new())
        }
    }

    impl Default for AxWaitQueueHandle {
        fn default() -> Self {
            Self::new()
        }
    }

    pub fn ax_current_task_id() -> u64 {
        ax_runtime::task::thread::current::current_thread_id()
            .unwrap_or_else(|error| panic!("current task is unavailable: {error}"))
            .as_u64()
    }

    pub fn ax_spawn<F>(f: F, name: alloc::string::String, stack_size: usize) -> AxTaskHandle
    where
        F: FnOnce() + Send + 'static,
    {
        ax_spawn_with_policy(f, name, stack_size, SchedulePolicy::default(), None)
            .unwrap_or_else(|error| panic!("failed to spawn task: {error}"))
    }

    pub fn ax_spawn_with_policy<F>(
        f: F,
        name: alloc::string::String,
        stack_size: usize,
        policy: SchedulePolicy,
        affinity: Option<AxCpuMask>,
    ) -> crate::ApiResult<AxTaskHandle>
    where
        F: FnOnce() + Send + 'static,
    {
        check_app_policy(policy)?;
        let mut builder = ax_runtime::thread::builder(name)
            .stack_size(stack_size)
            .policy(policy);
        if let Some(mask) = affinity {
            builder = builder.affinity(task_affinity(mask)?);
        }
        let inner = builder.spawn(f)?;
        Ok(AxTaskHandle::from_thread(inner))
    }

    #[track_caller]
    pub fn ax_wait_for_exit(task: AxTaskHandle) -> i32 {
        (task.inner).join()
            .unwrap_or_else(|error| panic!("failed to join task: {error}"))
    }

    pub fn ax_set_current_priority(prio: isize) -> crate::ApiResult {
        let nice = i8::try_from(prio)
            .ok()
            .and_then(|value| Nice::new(value).ok())
            .ok_or(crate::ApiError::InvalidInput)?;
        let thread = task_result(
            ax_runtime::task::thread::current::current_thread_handle(),
            "read current task handle",
        )?;
        let policy = thread.base_policy();
        let SchedulePolicy::Fair { mode, .. } = policy else {
            return Err(crate::ApiError::OperationNotSupported);
        };
        task_result(
            thread.set_policy(SchedulePolicy::fair(nice, mode)),
            "set current task priority",
        )
    }

    fn check_app_policy(policy: SchedulePolicy) -> crate::ApiResult {
        if policy == SchedulePolicy::KernelStop {
            return Err(crate::ApiError::OperationNotSupported);
        }
        Ok(())
    }

    pub fn ax_set_current_policy(policy: SchedulePolicy) -> crate::ApiResult {
        check_app_policy(policy)?;
        let thread = task_result(
            ax_runtime::task::thread::current::current_thread_handle(),
            "read current task handle",
        )?;
        task_result(thread.set_policy(policy), "set current task policy")
    }

    /// Updates the reservation of a task already running under Deadline policy.
    ///
    /// Other policies return [`ApiError::OperationNotSupported`]; use
    /// [`ax_set_current_policy`] with a Deadline policy to enter it.
    pub fn ax_set_current_deadline(
        runtime_ns: u64,
        deadline_ns: u64,
        period_ns: u64,
        flags: u32,
    ) -> crate::ApiResult {
        let thread = task_result(
            ax_runtime::task::thread::current::current_thread_handle(),
            "read current task handle",
        )?;
        let policy = deadline_policy_for_current(
            thread.base_policy(),
            runtime_ns,
            deadline_ns,
            period_ns,
            flags,
        )?;
        task_result(thread.set_policy(policy), "set current task deadline")
    }

    /// Returns the current task's base scheduling policy.
    pub fn ax_get_current_policy() -> crate::ApiResult<AxSchedPolicy> {
        let thread = task_result(
            ax_runtime::task::thread::current::current_thread_handle(),
            "read current task handle",
        )?;
        policy_to_ax(thread.base_policy())
    }

    #[track_caller]
    pub fn ax_set_current_affinity(cpumask: AxCpuMask) -> crate::ApiResult {
        let affinity = task_affinity(cpumask)?;
        task_result(
            ax_runtime::task::thread::current::set_current_thread_affinity(affinity),
            "set current task affinity",
        )
    }

    #[track_caller]
    pub fn ax_wait_queue_wait(wq: &AxWaitQueueHandle, timeout: Option<Duration>) -> bool {
        if let Some(dur) = timeout {
            return wq.0.wait_timeout(dur);
        }

        wq.0.wait();
        false
    }

    #[track_caller]
    pub fn ax_wait_queue_wait_until(
        wq: &AxWaitQueueHandle,
        until_condition: impl Fn() -> bool,
        timeout: Option<Duration>,
    ) -> bool {
        if let Some(dur) = timeout {
            return wq.0.wait_timeout_until(dur, until_condition);
        }

        wq.0.wait_until(until_condition);
        false
    }

    /// Blocks until `until_condition` becomes true or the absolute monotonic
    /// `deadline` elapses.
    ///
    /// Returns `true` only when the deadline wins.
    #[track_caller]
    pub fn ax_wait_queue_wait_until_deadline(
        wq: &AxWaitQueueHandle,
        deadline: Duration,
        until_condition: impl Fn() -> bool,
    ) -> bool {
        wq.0.wait_until_deadline(
            u64::try_from(deadline.as_nanos())
                .ok()
                .and_then(ax_runtime::task::time::MonotonicDeadline::from_nanos)
                .expect("wait deadline exceeds the kernel monotonic time domain"),
            until_condition,
        )
    }

    pub fn ax_wait_queue_wake(wq: &AxWaitQueueHandle, count: u32) -> usize {
        let mut woken = 0;
        if count == u32::MAX {
            while wq.0.notify_one() {
                woken += 1;
            }
        } else {
            for _ in 0..count {
                if !wq.0.notify_one() {
                    break;
                }
                woken += 1;
            }
        }
        woken
    }

    fn task_result<T>(
        result: Result<T, ax_runtime::task::thread::TaskError>,
        operation: &'static str,
    ) -> crate::ApiResult<T> {
        result.map_err(|error| {
            ax_log::warn!("{operation} failed: {error}");
            error.into()
        })
    }

    fn task_affinity(cpumask: AxCpuMask) -> crate::ApiResult<CpuSet> {
        let topology_len = task_result(
            ax_runtime::task::sched::cpu_topology_len(),
            "read task CPU topology",
        )?;
        cpu_set_from_mask(cpumask, topology_len)
    }

    fn cpu_set_from_mask(cpumask: AxCpuMask, topology_len: usize) -> crate::ApiResult<CpuSet> {
        if cpumask.is_empty() {
            return Err(crate::ApiError::InvalidInput);
        }
        let mut affinity = CpuSet::empty(topology_len);
        for cpu_index in &cpumask {
            let cpu_index =
                u32::try_from(cpu_index).map_err(|_| crate::ApiError::InvalidInput)?;
            if !affinity.insert(CpuId::new(cpu_index)) {
                return Err(crate::ApiError::InvalidInput);
            }
        }
        Ok(affinity)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn cpu_mask_conversion_preserves_allowed_cpu() {
            let affinity = cpu_set_from_mask(AxCpuMask::one_shot(0), 1).unwrap();

            assert!(affinity.contains(CpuId::new(0)));
        }

        #[test]
        fn cpu_mask_conversion_rejects_empty_mask() {
            assert_eq!(
                cpu_set_from_mask(AxCpuMask::new(), 1),
                Err(crate::ApiError::InvalidInput)
            );
        }

        #[test]
        fn cpu_mask_conversion_rejects_cpu_outside_topology() {
            assert_eq!(
                cpu_set_from_mask(AxCpuMask::one_shot(0), 0),
                Err(crate::ApiError::InvalidInput)
            );
        }

        #[test]
        fn pi_chain_limit_maps_to_bad_state() {
            assert_eq!(
                ax_io::IoError::from(crate::ApiError::from(
                    ax_runtime::task::thread::TaskError::PiChainLimit { limit: 8 }
                )),
                ax_io::IoError::BadState
            );
        }

        #[test]
        fn thread_capacity_maps_to_linux_eagain() {
            assert_eq!(
                ax_io::IoError::from(crate::ApiError::from(
                    ax_runtime::task::thread::TaskError::ThreadCapacity
                )),
                ax_io::IoError::WouldBlock
            );
        }

        use ax_runtime::task::sched::{
            DeadlineFlags, DeadlinePolicy, FairMode, Nice, RtPriority, SchedulePolicy,
        };

        #[test]
        fn ax_policy_converts_valid_tagged_policies() {
            assert_eq!(
                policy_from_ax(AxSchedPolicy::Fair { nice: -20 }).unwrap(),
                SchedulePolicy::fair(Nice::new(-20).unwrap(), FairMode::Normal)
            );
            assert_eq!(
                policy_from_ax(AxSchedPolicy::Fifo { priority: 99 }).unwrap(),
                SchedulePolicy::fifo(RtPriority::new(99).unwrap())
            );
            assert_eq!(
                policy_from_ax(AxSchedPolicy::RoundRobin {
                    priority: 42,
                    quantum_ms: 5,
                })
                .unwrap(),
                SchedulePolicy::round_robin_with_quantum(
                    RtPriority::new(42).unwrap(),
                    5_000_000
                )
                .unwrap()
            );
            assert_eq!(
                policy_from_ax(AxSchedPolicy::Deadline {
                    runtime_ns: 1_000_000,
                    deadline_ns: 2_000_000,
                    period_ns: 4_000_000,
                    flags: 0b101,
                })
                .unwrap(),
                SchedulePolicy::deadline(
                    DeadlinePolicy::new(
                        1_000_000,
                        2_000_000,
                        4_000_000,
                        DeadlineFlags::RECLAIM | DeadlineFlags::RESET_ON_FORK,
                    )
                    .unwrap()
                )
            );
        }

        #[test]
        fn ax_deadline_update_requires_current_deadline_policy() {
            for current in [
                SchedulePolicy::fair(Nice::ZERO, FairMode::Normal),
                SchedulePolicy::fifo(RtPriority::new(1).unwrap()),
                SchedulePolicy::round_robin_with_quantum(RtPriority::new(1).unwrap(), 1_000_000)
                    .unwrap(),
            ] {
                assert_eq!(
                    deadline_policy_for_current(current, 1, 2, 3, 0),
                    Err(crate::ApiError::OperationNotSupported)
                );
            }
            let current = SchedulePolicy::deadline(
                DeadlinePolicy::new(1, 2, 3, DeadlineFlags::NONE).unwrap(),
            );
            assert_eq!(
                deadline_policy_for_current(current, 4, 5, 6, 0).unwrap(),
                SchedulePolicy::deadline(
                    DeadlinePolicy::new(4, 5, 6, DeadlineFlags::NONE).unwrap()
                )
            );
        }

        #[test]
        fn ax_policy_rejects_invalid_parameters() {
            for nice in [-21, 20] {
                assert_eq!(
                    policy_from_ax(AxSchedPolicy::Fair { nice }),
                    Err(crate::ApiError::InvalidInput)
                );
            }
            for priority in [0, 100] {
                assert_eq!(
                    policy_from_ax(AxSchedPolicy::Fifo { priority }),
                    Err(crate::ApiError::InvalidInput)
                );
                assert_eq!(
                    policy_from_ax(AxSchedPolicy::RoundRobin {
                        priority,
                        quantum_ms: 1,
                    }),
                    Err(crate::ApiError::InvalidInput)
                );
            }
            assert_eq!(
                policy_from_ax(AxSchedPolicy::RoundRobin {
                    priority: 1,
                    quantum_ms: 0,
                }),
                Err(crate::ApiError::InvalidInput)
            );
            assert_eq!(
                policy_from_ax(AxSchedPolicy::RoundRobin {
                    priority: 1,
                    quantum_ms: u64::MAX,
                }),
                Err(crate::ApiError::InvalidInput)
            );
            for (runtime_ns, deadline_ns, period_ns) in [
                (0, 1, 1),
                (2, 1, 1),
                (1, 2, 1),
                (1, 1, 1_u64 << 63),
            ] {
                assert_eq!(
                    policy_from_ax(AxSchedPolicy::Deadline {
                        runtime_ns,
                        deadline_ns,
                        period_ns,
                        flags: 0,
                    }),
                    Err(crate::ApiError::InvalidInput)
                );
            }
            assert_eq!(
                policy_from_ax(AxSchedPolicy::Deadline {
                    runtime_ns: 1,
                    deadline_ns: 1,
                    period_ns: 1,
                    flags: 1 << 31,
                }),
                Err(crate::ApiError::InvalidInput)
            );
        }

        #[test]
        fn ax_policy_reads_back_supported_core_policies() {
            assert_eq!(
                policy_to_ax(SchedulePolicy::fair(
                    Nice::new(7).unwrap(),
                    FairMode::Normal
                )),
                Ok(AxSchedPolicy::Fair { nice: 7 })
            );
            assert_eq!(
                policy_to_ax(SchedulePolicy::fifo(RtPriority::new(1).unwrap())),
                Ok(AxSchedPolicy::Fifo { priority: 1 })
            );
            assert_eq!(
                policy_to_ax(
                    SchedulePolicy::round_robin_with_quantum(
                        RtPriority::new(50).unwrap(),
                        7_000_000
                    )
                    .unwrap()
                ),
                Ok(AxSchedPolicy::RoundRobin {
                    priority: 50,
                    quantum_ms: 7,
                })
            );
            assert_eq!(
                policy_to_ax(
                    SchedulePolicy::round_robin_with_quantum(
                        RtPriority::new(50).unwrap(),
                        1_500_000
                    )
                    .unwrap()
                ),
                Err(crate::ApiError::OperationNotSupported)
            );
            assert_eq!(
                policy_to_ax(SchedulePolicy::deadline(
                    DeadlinePolicy::new(
                        1_000_000,
                        2_000_000,
                        4_000_000,
                        DeadlineFlags::RECLAIM | DeadlineFlags::DL_OVERRUN,
                    )
                    .unwrap()
                )),
                Ok(AxSchedPolicy::Deadline {
                    runtime_ns: 1_000_000,
                    deadline_ns: 2_000_000,
                    period_ns: 4_000_000,
                    flags: (DeadlineFlags::RECLAIM | DeadlineFlags::DL_OVERRUN).bits(),
                })
            );
        }

        #[test]
        fn ax_policy_rejects_non_application_policies() {
            assert_eq!(
                policy_to_ax(SchedulePolicy::kernel_stop()),
                Err(crate::ApiError::OperationNotSupported)
            );
            assert_eq!(
                policy_to_ax(SchedulePolicy::fair(Nice::ZERO, FairMode::Batch)),
                Err(crate::ApiError::OperationNotSupported)
            );
        }
    }

}
