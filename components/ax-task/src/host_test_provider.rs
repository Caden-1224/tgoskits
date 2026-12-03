//! Host-test `TaskRuntime` provider: link-complete stubs for unit-test and integration-test binaries.
//! Only the operations used by host synchronization tests are functional.

use crate::{
    runtime::{
        RuntimeHandleResult, RuntimeStatus, TaskSystemHandle,
        cpu::{
            CpuRemoteHandle, CurrentCpuOwnerHandles, IrqGuardToken, LocalIrqState,
            PreemptGuardToken, RqClockSample, RuntimeCpuId, SchedulerDeadlineUpdate,
            SchedulerRuntimeDeadline,
        },
        resource::{
            AddressSpaceDestroyOutcome, AddressSpaceHandle, AddressSpaceMembarrierState,
            AddressSpaceReclaimArmOutcome, ExecutionContextHandle, KernelContextRequest,
            MembarrierRegistration, MembarrierRegistrationPhase, RuntimeMembarrierAction,
            StackHandle, StackRequest, TlsHandle, UserContextRequest,
        },
        switch::{
            ContextThreadBinding, CurrentThreadPublication, RuntimeScheduleOrigin,
            RuntimeSchedulerEntry, RuntimeSchedulerFrameEnterResult, RuntimeSchedulerReturn,
            RuntimeSwitchPlan, SchedSwitchRecord, ThreadIdentityV1,
        },
        task_runtime,
    },
    sched::SchedulerTimestamp,
    time::MonotonicInstant,
};

pub(crate) struct HostTaskRuntime;

fn host_now_ns() -> u64 {
    crate::testing::now_ns()
}

fn host_now() -> MonotonicInstant {
    MonotonicInstant::from_nanos(host_now_ns()).expect("host monotonic clock stays in ktime range")
}

task_runtime::impl_trait! {
    impl TaskRuntime for HostTaskRuntime {
        unsafe fn task_system_handle() -> TaskSystemHandle {
            TaskSystemHandle::NONE
        }
        unsafe fn current_cpu_owner_handles() -> CurrentCpuOwnerHandles {
            CurrentCpuOwnerHandles::NONE
        }
        unsafe fn current_cpu_remote_handle() -> CpuRemoteHandle {
            CpuRemoteHandle::NONE
        }
        fn current_thread_identity() -> ThreadIdentityV1 {
            crate::testing::current_identity()
        }
        fn current_thread_publication() -> CurrentThreadPublication {
            crate::testing::current_publication()
        }
        fn current_preemption_pending() -> bool {
            false
        }
        unsafe fn cpu_remote_handle(cpu: RuntimeCpuId) -> CpuRemoteHandle {
            let _ = cpu;
            CpuRemoteHandle::NONE
        }
        unsafe fn current_cpu_id() -> RuntimeCpuId {
            RuntimeCpuId::new(0)
        }
        fn prepare_cpu_online(cpu: RuntimeCpuId) -> RuntimeStatus {
            let _ = cpu;
            RuntimeStatus::Unsupported
        }
        fn prepare_cpu_offline(cpu: RuntimeCpuId) -> RuntimeStatus {
            let _ = cpu;
            RuntimeStatus::Unsupported
        }
        fn local_irq_save_and_disable() -> LocalIrqState {
            // SAFETY: host threads have no architecture IRQ state to save; zero
            // is the provider-defined marker consumed by local_irq_restore.
            unsafe { LocalIrqState::from_raw(0) }
        }
        unsafe fn local_irq_restore(state: LocalIrqState) {
            debug_assert_eq!(state.into_raw(), 0);
        }
        fn irq_guard_enter() -> IrqGuardToken {
            IrqGuardToken::NONE
        }
        unsafe fn irq_guard_exit(token: IrqGuardToken) {
            debug_assert!(token.is_none());
        }
        fn preempt_guard_enter() -> PreemptGuardToken {
            PreemptGuardToken::NONE
        }
        unsafe fn preempt_guard_exit(token: PreemptGuardToken) {
            debug_assert!(token.is_none());
        }
        unsafe fn preempt_guard_exit_irq_return(token: PreemptGuardToken) {
            debug_assert!(token.is_none());
        }
        fn hardirq_enter() {}
        fn hardirq_exit() {}
        fn publish_local_scheduler_work() -> bool {
            false
        }
        fn finish_context_switch_tail() -> bool {
            true
        }
        fn finish_initial_context_switch() {}
        fn scheduler_frame_guard_enter(
            origin: RuntimeScheduleOrigin,
            entry: RuntimeSchedulerEntry,
        ) -> RuntimeSchedulerFrameEnterResult {
            let _ = (origin, entry);
            RuntimeSchedulerFrameEnterResult::failure()
        }
        fn scheduler_frame_guard_exit(
            return_to: RuntimeSchedulerReturn,
            needs_reschedule: bool,
        ) -> bool {
            let _ = (return_to, needs_reschedule);
            false
        }
        fn in_hard_irq() -> bool {
            false
        }
        fn validate_schedule_context(origin: RuntimeScheduleOrigin) -> RuntimeStatus {
            let _ = origin;
            RuntimeStatus::Success
        }
        fn validate_owner_cpu_context() -> RuntimeStatus {
            RuntimeStatus::Success
        }
        fn monotonic_now() -> MonotonicInstant {
            host_now()
        }
        fn rq_clock_sample() -> RqClockSample {
            RqClockSample::without_irq_time_accounting(SchedulerTimestamp::from_nanos(host_now_ns()))
        }
        fn publish_scheduler_deadline(update: SchedulerDeadlineUpdate) {
            let _ = update;
        }
        fn publish_scheduler_runtime_deadline(update: SchedulerRuntimeDeadline) {
            let _ = update;
        }
        fn notify_scheduler_cpu(cpu: RuntimeCpuId) -> RuntimeStatus {
            let _ = cpu;
            RuntimeStatus::Unsupported
        }
        fn idle_exit_restart_scheduler_tick() {}
        fn wait_for_interrupt() {}
        fn allocate_stack(request: StackRequest) -> RuntimeHandleResult {
            let _ = request;
            RuntimeHandleResult::failure(RuntimeStatus::Unsupported)
        }
        fn deallocate_stack(stack: StackHandle) {
            debug_assert!(stack.is_none());
        }
        fn allocate_kernel_tls() -> RuntimeHandleResult {
            RuntimeHandleResult::failure(RuntimeStatus::Unsupported)
        }
        fn deallocate_tls(tls: TlsHandle) {
            debug_assert!(tls.is_none());
        }
        fn create_kernel_context(request: KernelContextRequest) -> RuntimeHandleResult {
            let _ = request;
            RuntimeHandleResult::failure(RuntimeStatus::Unsupported)
        }
        fn create_user_context(request: UserContextRequest) -> RuntimeHandleResult {
            let _ = request;
            RuntimeHandleResult::failure(RuntimeStatus::Unsupported)
        }
        fn bind_context_thread(binding: ContextThreadBinding) -> RuntimeStatus {
            let _ = binding;
            RuntimeStatus::Unsupported
        }
        fn destroy_context(context: ExecutionContextHandle) {
            debug_assert!(context.is_none());
        }
        fn destroy_address_space(address_space: AddressSpaceHandle) -> AddressSpaceDestroyOutcome {
            debug_assert!(address_space.is_none());
            AddressSpaceDestroyOutcome::Released
        }
        fn arm_address_space_reclaim(
            address_space: AddressSpaceHandle,
        ) -> AddressSpaceReclaimArmOutcome {
            debug_assert!(address_space.is_none());
            AddressSpaceReclaimArmOutcome::Ready
        }
        fn address_space_membarrier_state(
            address_space: AddressSpaceHandle,
        ) -> AddressSpaceMembarrierState {
            debug_assert!(address_space.is_none());
            AddressSpaceMembarrierState::NONE
        }
        fn update_address_space_membarrier_state(
            address_space: AddressSpaceHandle,
            registration: MembarrierRegistration,
            phase: MembarrierRegistrationPhase,
        ) -> AddressSpaceMembarrierState {
            let _ = (address_space, registration, phase);
            AddressSpaceMembarrierState::NONE
        }
        fn synchronize_membarrier_cpu(
            cpu: RuntimeCpuId,
            action: RuntimeMembarrierAction,
        ) -> RuntimeStatus {
            let _ = (cpu, action);
            RuntimeStatus::Unsupported
        }
        unsafe fn switch_context(plan: RuntimeSwitchPlan) {
            let _ = plan;
            panic!("host-test TaskRuntime does not schedule kernel threads")
        }
        fn flush_tlb_local(start: usize, size: usize) {
            let _ = (start, size);
        }
        fn trace_sched_switch(record: SchedSwitchRecord) -> Option<fn()> {
            let _ = record;
            None
        }
        fn emergency_console_write(message: &str) {
            std::eprintln!("{message}");
        }
        fn fatal_invariant(code: u32, argument: usize) -> ! {
            panic!("host-test TaskRuntime fatal invariant {code:#x} argument {argument:#x}")
        }
    }
}
