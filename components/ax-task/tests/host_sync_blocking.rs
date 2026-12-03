//! Real-thread blocking and wakeup tests for the scheduler synchronization
//! primitives.
//!
//! Each worker thread installs a synthetic host-test scheduler context through
//! `ax_task::testing`. The wait-queue, semaphore, and queue algorithms under
//! test are the production implementations; only the runtime park boundary is
//! replaced by the standard library's thread park/unpark protocol.

#![cfg(feature = "host-test")]

use std::{
    sync::{Arc, Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};

use ax_task::{
    sched::{RtPriority, SchedulePolicy},
    sync::{PrioritySemaphore, PrioritySemaphoreError, PriorityWaitQueue, Queue, QueueError},
    testing,
};

/// Host blocking tests share process-wide park counters, so run them serially.
static HOST_SYNC_LOCK: Mutex<()> = Mutex::new(());

fn test_lock() -> MutexGuard<'static, ()> {
    HOST_SYNC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn fifo(priority: u8) -> SchedulePolicy {
    SchedulePolicy::Fifo {
        priority: RtPriority::new(priority).expect("test priority is valid"),
    }
}

fn init_current(policy: SchedulePolicy) {
    testing::init_current_thread(policy).expect("host-test scheduler context");
}

fn init_main() {
    init_current(SchedulePolicy::default());
}

fn wait_for_blocked(count: usize) {
    assert!(
        testing::wait_until_blocked(count, Duration::from_secs(2)),
        "timed out waiting for {count} blocked host threads; observed {}",
        testing::blocked_thread_count(),
    );
}

#[test]
fn priority_wait_queue_wakes_highest_priority_waiter_first() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(PriorityWaitQueue::new());
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let mut workers = Vec::new();

    for (name, priority) in [("high", 10), ("mid", 5), ("low", 1)] {
        let queue = Arc::clone(&queue);
        let sender = sender.clone();
        workers.push(thread::spawn(move || {
            init_current(fifo(priority));
            queue.wait();
            sender.send(name).expect("test receiver remains live");
        }));
    }
    wait_for_blocked(baseline + 3);

    for expected in ["high", "mid", "low"] {
        assert!(queue.notify_one(), "one waiter must be selected");
        assert_eq!(
            receiver
                .recv_timeout(Duration::from_secs(1))
                .expect("waiter wake"),
            expected,
        );
    }
    for worker in workers {
        worker.join().expect("waiter thread");
    }
}

#[test]
fn priority_wait_queue_keeps_fifo_order_for_equal_priorities() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(PriorityWaitQueue::new());
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let mut workers = Vec::new();

    for (index, name) in ["first", "second", "third"].into_iter().enumerate() {
        let queue = Arc::clone(&queue);
        let sender = sender.clone();
        workers.push(thread::spawn(move || {
            init_current(fifo(5));
            queue.wait();
            sender.send(name).expect("test receiver remains live");
        }));
        wait_for_blocked(baseline + index + 1);
    }

    for expected in ["first", "second", "third"] {
        assert!(queue.notify_one());
        assert_eq!(
            receiver
                .recv_timeout(Duration::from_secs(1))
                .expect("waiter wake"),
            expected,
        );
    }
    for worker in workers {
        worker.join().expect("waiter thread");
    }
}

#[test]
fn priority_wait_queue_timeout_wins_when_no_notification_arrives() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(PriorityWaitQueue::new());
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let worker = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            init_current(SchedulePolicy::default());
            let started = Instant::now();
            let timed_out = queue.wait_timeout(Duration::from_millis(50));
            sender
                .send((timed_out, started.elapsed()))
                .expect("test receiver remains live");
        })
    };
    wait_for_blocked(baseline + 1);

    let (timed_out, elapsed) = receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("timeout result");
    assert!(timed_out, "wait_timeout must report the deadline winner");
    assert!(elapsed >= Duration::from_millis(40), "elapsed: {elapsed:?}");
    worker.join().expect("waiter thread");
}

#[test]
fn priority_wait_queue_notification_and_timeout_have_one_winner() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(PriorityWaitQueue::new());
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let worker = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            init_current(SchedulePolicy::default());
            let timed_out = queue.wait_timeout(Duration::from_millis(80));
            sender.send(timed_out).expect("test receiver remains live");
        })
    };
    wait_for_blocked(baseline + 1);
    let notified = queue.notify_one();
    let timed_out = receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("waiter result");
    assert_eq!(
        notified, !timed_out,
        "notification and timeout must not both win"
    );
    worker.join().expect("waiter thread");
}

#[test]
fn priority_wait_queue_timeout_race_never_loses_a_wakeup() {
    let _serial = test_lock();
    init_main();
    for iteration in 0..8 {
        let queue = Arc::new(PriorityWaitQueue::new());
        let (sender, receiver) = mpsc::channel();
        let baseline = testing::park_epoch();
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                init_current(SchedulePolicy::default());
                let timed_out = queue.wait_timeout(Duration::from_millis(100));
                sender.send(timed_out).expect("test receiver remains live");
            })
        };
        wait_for_blocked(baseline + 1);
        let notified = queue.notify_one();
        let timed_out = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("waiter result");
        assert_eq!(
            notified, !timed_out,
            "iteration {iteration}: notification/timeout mismatch"
        );
        worker.join().expect("waiter thread");
    }
}

#[test]
fn priority_semaphore_grants_permits_in_priority_order() {
    let _serial = test_lock();
    init_main();
    let semaphore = Arc::new(PrioritySemaphore::new(0));
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let mut workers = Vec::new();

    for (name, priority) in [("high", 10), ("mid", 5), ("low", 1)] {
        let semaphore = Arc::clone(&semaphore);
        let sender = sender.clone();
        workers.push(thread::spawn(move || {
            init_current(fifo(priority));
            semaphore.down().expect("permit grant");
            sender.send(name).expect("test receiver remains live");
        }));
    }
    wait_for_blocked(baseline + 3);

    for expected in ["high", "mid", "low"] {
        semaphore.up().expect("release permit");
        assert_eq!(
            receiver
                .recv_timeout(Duration::from_secs(1))
                .expect("permit wake"),
            expected,
        );
    }
    for worker in workers {
        worker.join().expect("waiter thread");
    }
}

#[test]
fn priority_semaphore_keeps_fifo_order_for_equal_priorities() {
    let _serial = test_lock();
    init_main();
    let semaphore = Arc::new(PrioritySemaphore::new(0));
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let mut workers = Vec::new();

    for (index, name) in ["first", "second", "third"].into_iter().enumerate() {
        let semaphore = Arc::clone(&semaphore);
        let sender = sender.clone();
        workers.push(thread::spawn(move || {
            init_current(fifo(5));
            semaphore.down().expect("permit grant");
            sender.send(name).expect("test receiver remains live");
        }));
        wait_for_blocked(baseline + index + 1);
    }

    for expected in ["first", "second", "third"] {
        semaphore.up().expect("release permit");
        assert_eq!(
            receiver
                .recv_timeout(Duration::from_secs(1))
                .expect("permit wake"),
            expected,
        );
    }
    for worker in workers {
        worker.join().expect("waiter thread");
    }
}

#[test]
fn priority_semaphore_timeout_expires_without_losing_a_permit() {
    let _serial = test_lock();
    init_main();
    let semaphore = Arc::new(PrioritySemaphore::new(0));
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let worker = {
        let semaphore = Arc::clone(&semaphore);
        thread::spawn(move || {
            init_current(SchedulePolicy::default());
            let started = Instant::now();
            let result = semaphore.down_timeout(Duration::from_millis(50));
            sender
                .send((result, started.elapsed()))
                .expect("test receiver remains live");
        })
    };
    wait_for_blocked(baseline + 1);

    let (result, elapsed) = receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("timeout result");
    assert!(
        matches!(result, Err(PrioritySemaphoreError::TimedOut)),
        "expected TimedOut, got {result:?}"
    );
    assert!(elapsed >= Duration::from_millis(40), "elapsed: {elapsed:?}");
    assert!(
        !semaphore.try_down(),
        "a timed-out waiter must not create a permit"
    );
    worker.join().expect("waiter thread");
}

#[test]
fn priority_semaphore_grant_and_timeout_have_one_winner() {
    let _serial = test_lock();
    init_main();
    for _ in 0..8 {
        let semaphore = Arc::new(PrioritySemaphore::new(0));
        let (sender, receiver) = mpsc::channel();
        let baseline = testing::park_epoch();
        let worker = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || {
                init_current(SchedulePolicy::default());
                let result = semaphore.down_timeout(Duration::from_millis(100));
                sender.send(result).expect("test receiver remains live");
            })
        };
        wait_for_blocked(baseline + 1);
        semaphore.up().expect("release permit");
        let result = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("waiter result");
        match result {
            Ok(()) => assert!(
                !semaphore.try_down(),
                "a granted permit must not also remain available"
            ),
            Err(PrioritySemaphoreError::TimedOut) => assert!(
                semaphore.try_down(),
                "a timed-out waiter must not consume the released permit"
            ),
            other => panic!("unexpected semaphore result: {other:?}"),
        }
        worker.join().expect("waiter thread");
    }
}

#[test]
fn queue_send_blocks_until_receiver_frees_a_slot() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(Queue::<u32, 2>::new());
    queue.try_send_from_isr(1).expect("first slot");
    queue.try_send_from_isr(2).expect("second slot");
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let worker = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            init_current(SchedulePolicy::default());
            sender
                .send(queue.send(3, None))
                .expect("test receiver remains live");
        })
    };
    wait_for_blocked(baseline + 1);

    assert_eq!(queue.recv(Some(Duration::ZERO)), Ok(1));
    assert_eq!(receiver.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));
    assert_eq!(queue.recv(Some(Duration::ZERO)), Ok(2));
    assert_eq!(queue.recv(Some(Duration::ZERO)), Ok(3));
    worker.join().expect("producer thread");
}

#[test]
fn queue_recv_blocks_until_sender_publishes() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(Queue::<u32, 2>::new());
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let worker = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            init_current(SchedulePolicy::default());
            sender
                .send(queue.recv(None))
                .expect("test receiver remains live");
        })
    };
    wait_for_blocked(baseline + 1);

    queue.try_send_from_isr(7).expect("queue send");
    assert_eq!(receiver.recv_timeout(Duration::from_secs(1)), Ok(Ok(7)));
    worker.join().expect("consumer thread");
}

#[test]
fn queue_recv_reports_timeout_after_the_deadline() {
    let _serial = test_lock();
    init_main();
    let queue = Queue::<u32, 2>::new();
    let started = Instant::now();
    let result = queue.recv(Some(Duration::from_millis(50)));
    let elapsed = started.elapsed();
    assert!(
        matches!(result, Err(QueueError::Timeout)),
        "expected Timeout, got {result:?}"
    );
    assert!(elapsed >= Duration::from_millis(40), "elapsed: {elapsed:?}");
}

#[test]
fn queue_send_reports_timeout_when_full() {
    let _serial = test_lock();
    init_main();
    let queue = Queue::<u32, 1>::new();
    queue.try_send_from_isr(1).expect("fill queue");
    let started = Instant::now();
    let result = queue.send(2, Some(Duration::from_millis(50)));
    let elapsed = started.elapsed();
    assert!(
        matches!(result, Err(QueueError::Timeout)),
        "expected Timeout, got {result:?}"
    );
    assert!(elapsed >= Duration::from_millis(40), "elapsed: {elapsed:?}");
}

#[test]
fn queue_close_wakes_a_blocked_receiver() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(Queue::<u32, 2>::new());
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let worker = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            init_current(SchedulePolicy::default());
            sender
                .send(queue.recv(None))
                .expect("test receiver remains live");
        })
    };
    wait_for_blocked(baseline + 1);

    queue.close();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(1)),
        Ok(Err(QueueError::Closed))
    );
    worker.join().expect("consumer thread");
}

#[test]
fn queue_close_wakes_a_blocked_sender() {
    let _serial = test_lock();
    init_main();
    let queue = Arc::new(Queue::<u32, 1>::new());
    queue.try_send_from_isr(1).expect("fill queue");
    let (sender, receiver) = mpsc::channel();
    let baseline = testing::park_epoch();
    let worker = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            init_current(SchedulePolicy::default());
            sender
                .send(queue.send(2, None))
                .expect("test receiver remains live");
        })
    };
    wait_for_blocked(baseline + 1);

    queue.close();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(1)),
        Ok(Err(QueueError::Closed))
    );
    worker.join().expect("producer thread");
}

#[test]
fn queue_timeout_race_preserves_the_queued_element() {
    let _serial = test_lock();
    init_main();
    for _ in 0..8 {
        let queue = Arc::new(Queue::<u32, 1>::new());
        let (sender, receiver) = mpsc::channel();
        let baseline = testing::park_epoch();
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                init_current(SchedulePolicy::default());
                sender
                    .send(queue.recv(Some(Duration::from_millis(100))))
                    .expect("test receiver remains live");
            })
        };
        wait_for_blocked(baseline + 1);
        queue.try_send_from_isr(9).expect("queue send");

        let result = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("consumer result");
        match result {
            Ok(value) => {
                assert_eq!(value, 9);
                assert!(queue.is_empty(), "a delivered element must leave the queue");
            }
            Err(QueueError::Timeout) => {
                assert_eq!(
                    queue.try_recv_from_isr(),
                    Ok(9),
                    "a timed-out receive must leave the element queued"
                );
            }
            other => panic!("unexpected queue result: {other:?}"),
        }
        worker.join().expect("consumer thread");
    }
}
