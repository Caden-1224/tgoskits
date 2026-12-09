//! ArceOS stack defaults and architecture-specific user context assembly.

use ax_task::thread::{PreparedThread, ThreadBuilder};

use super::*;

/// Applies ArceOS stack and guard-page defaults to the common thread builder.
pub fn builder(name: String) -> ThreadBuilder {
    ThreadBuilder::new(name)
        .stack_size(default_task_stack_size())
        .guard_size(if cfg!(feature = "paging") {
            PAGE_SIZE
        } else {
            0
        })
}

/// Starts a pinned FIFO kernel task from the single static pool slot.
///
/// The stack and scheduler objects (including `TaskNotification` wait state)
/// are reserved together. If the slot is still in use this returns
/// `TaskError::ThreadBusy`; if the arena cannot fit the construction it
/// returns the runtime no-memory error. Neither case falls back to the heap.
/// Uses a 5 KiB stack. Like ordinary kernel threads, the entry function must
/// stay within its stack budget. The task body can explicitly call APIs that
/// allocate; only construction, notification wait/wake, and retirement are
/// covered by the pool-backed path.
#[cfg(feature = "static-task-pool")]
pub fn spawn_static(
    name: &'static str,
    cpu: CpuId,
    priority: ax_task::sched::RtPriority,
    entry: fn(),
) -> Result<ax_task::thread::ThreadHandle, TaskError> {
    use ax_alloc::static_task_pool::{PoolError, construct};

    const STACK_SIZE: usize = 5 * 1024;
    if cfg!(any(
        kernel_tls,
        feature = "paging",
        feature = "fault-injection"
    )) {
        return Err(TaskError::RuntimeFailure(RuntimeStatus::Unsupported as u32));
    }
    let cpu_count = ax_hal::cpu_num();
    if cpu.as_usize() >= cpu_count {
        return Err(TaskError::InvalidCpu(cpu.as_u32()));
    }
    ax_task::thread::current::validate_blocking_context()?;
    // SAFETY: this is the built-in unpublished kernel constructor. It has no
    // caller callbacks and cannot enter the scheduler before `publish` below.
    let prepared = unsafe {
        construct(|| {
            let affinity = CpuSet::try_singleton(cpu_count, cpu)?;
            let mut task_name = String::new();
            task_name
                .try_reserve_exact(name.len())
                .map_err(|_| TaskError::RuntimeFailure(RuntimeStatus::NoMemory as u32))?;
            task_name.push_str(name);
            ThreadBuilder::new(task_name)
                .stack_size(STACK_SIZE)
                .policy(SchedulePolicy::fifo(priority))
                .affinity(affinity)
                .prepare(entry)
        })
    }
    .map_err(|error| match error {
        PoolError::Occupied => TaskError::ThreadBusy,
        PoolError::NoCpuArea => TaskError::NotInitialized,
        PoolError::UnsupportedAllocator => {
            TaskError::RuntimeFailure(RuntimeStatus::Unsupported as u32)
        }
    })??;
    prepared.publish()
}

/// Initial user address space and architecture-specific floating-point state.
pub struct UserContextOptions {
    pub(super) address_space: TaskAddressSpace,
    #[cfg(all(target_arch = "riscv64", feature = "fp-simd"))]
    pub(super) fp_state: Option<ax_hal::cpu::registers::FpState>,
    #[cfg(all(not(target_arch = "riscv64"), feature = "fp-simd", feature = "uspace"))]
    pub(super) inherit_current_fp: bool,
}
impl UserContextOptions {
    /// Creates a user context with the architecture's initial FP state.
    pub fn new(address_space: TaskAddressSpace) -> Self {
        Self {
            address_space,
            #[cfg(all(target_arch = "riscv64", feature = "fp-simd"))]
            fp_state: None,
            #[cfg(all(not(target_arch = "riscv64"), feature = "fp-simd", feature = "uspace"))]
            inherit_current_fp: false,
        }
    }
    /// Supplies the child's RISC-V floating-point register image.
    #[cfg(all(target_arch = "riscv64", feature = "fp-simd"))]
    pub fn with_fp_state(mut self, state: ax_hal::cpu::registers::FpState) -> Self {
        self.fp_state = Some(state);
        self
    }
    /// Captures the calling thread's user FP state during context preparation.
    #[cfg(all(not(target_arch = "riscv64"), feature = "fp-simd", feature = "uspace"))]
    pub fn inherit_current_fp(mut self) -> Self {
        self.inherit_current_fp = true;
        self
    }
}

/// Prepares user architecture resources without publishing or activating the task.
///
/// # Safety
/// `entry` must enter user mode only with the supplied address-space ownership and
/// initialized architecture state. Inherited FP state must belong to the caller.
pub unsafe fn prepare_user_thread(
    builder: ThreadBuilder,
    entry: impl FnOnce() + Send + 'static,
    options: UserContextOptions,
) -> Result<PreparedThread, TaskError> {
    #[cfg(all(not(target_arch = "riscv64"), feature = "fp-simd", feature = "uspace"))]
    if options.inherit_current_fp {
        context::validate_current_user_fp_clone_context()?;
    }
    // SAFETY: the resource factory installs the provided trampoline, and its
    // rollback owns every partial allocation until returning a complete bundle.
    unsafe {
        builder.prepare_with(entry, |request, trampoline| {
            create_user_resources(request, trampoline, options)
        })
    }
}

/// Exits an ArceOS task, preserving the primary bootstrap termination policy.
pub fn exit_current(code: i32) -> ! {
    if primary_bootstrap_thread() == current_thread_id().ok() {
        crate::terminate();
    }
    ax_task::thread::current::exit_current(code)
}
