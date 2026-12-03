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

#[test]
fn queue_supports_static_initialization() {
    static QUEUE: ax_task::sync::Queue<u8, 2> = ax_task::sync::Queue::new();

    assert_eq!(QUEUE.try_send_from_isr(1), Ok(()));
    assert_eq!(QUEUE.try_recv_from_isr(), Ok(1));
}

#[test]
fn queue_preserves_fifo_order_and_reports_full() {
    let queue: ax_task::sync::Queue<u32, 3> = ax_task::sync::Queue::new();

    assert_eq!(queue.capacity(), 3);
    assert_eq!(queue.len(), 0);
    assert_eq!(queue.remaining(), 3);
    assert!(queue.is_empty());
    assert!(matches!(
        queue.try_recv_from_isr(),
        Err(ax_task::sync::QueueError::Empty)
    ));

    assert_eq!(queue.try_send_from_isr(10), Ok(()));
    assert_eq!(queue.try_send_from_isr(20), Ok(()));
    assert_eq!(queue.try_send_from_isr(30), Ok(()));
    assert_eq!(queue.len(), 3);
    assert_eq!(queue.remaining(), 0);
    assert!(queue.is_full());
    assert!(matches!(
        queue.try_send_from_isr(40),
        Err(ax_task::sync::TrySendError::Full(40))
    ));

    assert_eq!(queue.try_recv_from_isr(), Ok(10));
    assert_eq!(queue.try_recv_from_isr(), Ok(20));
    assert_eq!(queue.try_recv_from_isr(), Ok(30));
    assert!(queue.is_empty());
    assert!(matches!(
        queue.try_recv_from_isr(),
        Err(ax_task::sync::QueueError::Empty)
    ));
}

#[test]
fn queue_zero_timeout_only_attempts_once() {
    let queue: ax_task::sync::Queue<u32, 1> = ax_task::sync::Queue::new();

    assert_eq!(queue.send(7, Some(core::time::Duration::ZERO)), Ok(()));
    assert!(matches!(
        queue.send(8, Some(core::time::Duration::ZERO)),
        Err(ax_task::sync::QueueError::Timeout)
    ));
    assert_eq!(queue.recv(Some(core::time::Duration::ZERO)), Ok(7));
    assert!(matches!(
        queue.recv(Some(core::time::Duration::ZERO)),
        Err(ax_task::sync::QueueError::Timeout)
    ));
}

#[test]
fn queue_close_drains_elements_then_returns_closed() {
    let queue: ax_task::sync::Queue<u32, 2> = ax_task::sync::Queue::new();
    assert_eq!(queue.try_send_from_isr(1), Ok(()));
    assert_eq!(queue.try_send_from_isr(2), Ok(()));

    queue.close();

    assert!(queue.is_closed());
    assert!(matches!(
        queue.try_send_from_isr(3),
        Err(ax_task::sync::TrySendError::Closed(3))
    ));
    assert!(matches!(
        queue.send(3, Some(core::time::Duration::ZERO)),
        Err(ax_task::sync::QueueError::Closed)
    ));
    assert_eq!(queue.recv(Some(core::time::Duration::ZERO)), Ok(1));
    assert_eq!(queue.recv(Some(core::time::Duration::ZERO)), Ok(2));
    assert!(matches!(
        queue.recv(Some(core::time::Duration::ZERO)),
        Err(ax_task::sync::QueueError::Closed)
    ));
    assert!(matches!(
        queue.try_recv_from_isr(),
        Err(ax_task::sync::QueueError::Closed)
    ));
}

#[test]
fn queue_reuses_slots_across_many_fill_drain_cycles() {
    let queue: ax_task::sync::Queue<u32, 3> = ax_task::sync::Queue::new();

    for round in 0..4u32 {
        for offset in 0..3u32 {
            let value = round * 3 + offset;
            assert_eq!(queue.try_send_from_isr(value), Ok(()));
        }
        for offset in 0..3u32 {
            assert_eq!(queue.try_recv_from_isr(), Ok(round * 3 + offset));
        }
    }
}

#[test]
fn queue_drop_releases_unconsumed_elements() {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};

    struct DropCounter(Arc<AtomicUsize>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    {
        let queue: ax_task::sync::Queue<DropCounter, 4> = ax_task::sync::Queue::new();
        assert!(queue.try_send_from_isr(DropCounter(drops.clone())).is_ok());
        assert!(queue.try_send_from_isr(DropCounter(drops.clone())).is_ok());
        let first = queue.try_recv_from_isr().expect("queued element");
        drop(first);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }
    assert_eq!(drops.load(Ordering::Relaxed), 2);
}

#[test]
fn queue_isr_send_returns_the_rejected_element() {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    struct DropCounter(Arc<AtomicUsize>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let queue: ax_task::sync::Queue<DropCounter, 1> = ax_task::sync::Queue::new();
    assert!(queue.try_send_from_isr(DropCounter(drops.clone())).is_ok());

    // The failure path must hand the element back instead of dropping it in
    // interrupt context.
    let element = match queue.try_send_from_isr(DropCounter(drops.clone())) {
        Err(ax_task::sync::TrySendError::Full(element)) => element,
        other => panic!("expected a full queue, got {other:?}"),
    };
    assert_eq!(drops.load(Ordering::Relaxed), 0);

    queue.close();
    let element = match queue.try_send_from_isr(element) {
        Err(ax_task::sync::TrySendError::Closed(element)) => element,
        other => panic!("expected a closed queue, got {other:?}"),
    };
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(element);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn queue_try_paths_handoff_between_host_threads_preserves_fifo() {
    use std::{
        sync::{Arc, mpsc},
        thread,
    };

    // Host threads stand in for the ISR producer / task consumer wiring; real
    // hard-IRQ entry and wake ordering remain QEMU / P4 checks.
    const ITEMS: u32 = 64;
    let queue: Arc<ax_task::sync::Queue<u32, 1>> = Arc::new(ax_task::sync::Queue::new());
    let (announce, announced) = mpsc::sync_channel(0);

    thread::scope(|scope| {
        let producer_queue = Arc::clone(&queue);
        let announce = announce.clone();
        scope.spawn(move || {
            for value in 0..ITEMS {
                loop {
                    match producer_queue.try_send_from_isr(value) {
                        Ok(()) => break,
                        Err(ax_task::sync::TrySendError::Full(_)) => thread::yield_now(),
                        Err(error) => panic!("unexpected try-send error: {error:?}"),
                    }
                }
                // Rendezvous: the consumer has received the announcement and
                // will drain the slot before the next send can succeed.
                announce
                    .send(())
                    .expect("consumer must receive every announcement");
            }
        });

        let consumer_queue = Arc::clone(&queue);
        scope.spawn(move || {
            for expected in 0..ITEMS {
                announced.recv().expect("producer must announce every item");
                match consumer_queue.try_recv_from_isr() {
                    Ok(value) => assert_eq!(value, expected),
                    Err(error) => panic!("unexpected try-receive error: {error:?}"),
                }
            }
        });
    });

    assert!(queue.is_empty());
}
