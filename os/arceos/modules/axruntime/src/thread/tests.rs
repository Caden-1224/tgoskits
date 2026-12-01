use super::*;

#[test]
fn secondary_bootstrap_retires_before_entering_idle_loop() {
    let bootstrap = ThreadId::from_parts(1, 1);
    let idle = ThreadId::from_parts(2, 1);

    assert_eq!(
        idle_entry_action(Some(bootstrap), Some(idle)).unwrap(),
        IdleEntryAction::RetireBootstrap,
    );
    assert_eq!(
        idle_entry_action(Some(idle), Some(idle)).unwrap(),
        IdleEntryAction::RunIdle,
    );
}

#[cfg(kernel_tls)]
#[test]
fn bootstrap_thread_rejects_a_missing_tls_resource() {
    // SAFETY: this inert non-zero identity is never dereferenced because
    // validation rejects the missing TLS resource first.
    let context = unsafe { ExecutionContextHandle::from_raw(1) };
    let result = assemble_bootstrap_resources(context, TlsHandle::NONE);

    assert!(matches!(result, Err(TaskError::InvalidRuntimeHandle)));
}

#[test]
fn priority_semaphore_try_down_and_up_preserve_permits() {
    let semaphore = ax_task::sync::PrioritySemaphore::new(1);
    assert!(semaphore.try_down());
    assert!(!semaphore.try_down());
    semaphore.up().expect("releasing a permit must succeed");
    assert!(semaphore.try_down());
}

#[test]
fn priority_semaphore_rejects_permit_overflow() {
    let semaphore = ax_task::sync::PrioritySemaphore::new(usize::MAX);
    assert!(matches!(
        semaphore.up(),
        Err(ax_task::sync::PrioritySemaphoreError::CountOverflow)
    ));
}

#[test]
fn priority_wait_queue_zero_timeout_is_immediate() {
    let queue = ax_task::sync::PriorityWaitQueue::new();
    assert!(queue.wait_timeout(core::time::Duration::ZERO));
}

#[test]
fn priority_wait_queue_notify_without_waiters_is_false() {
    let queue = ax_task::sync::PriorityWaitQueue::new();
    assert!(!queue.notify_one());
}
