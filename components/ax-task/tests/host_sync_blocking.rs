//! Real-thread blocking and wakeup tests for the scheduler synchronization
//! primitives.
//!
//! Each worker thread installs a synthetic host-test scheduler context through
//! `ax_task::testing`. The wait-queue, semaphore, and queue algorithms under
//! test are the production implementations; only the runtime park boundary is
//! replaced by the standard library's thread park/unpark protocol.

#![cfg(feature = "host-test")]

use std::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use ax_task::{
    sched::{RtPriority, SchedulePolicy},
    sync::{
        EventGroup, EventGroupError, EventWaitMode, PrioritySemaphore, PrioritySemaphoreError,
        PriorityWaitQueue, Queue, QueueError, TaskNotification, TaskNotificationError,
    },
    testing,
    thread::current::{CurrentParkStart, begin_current_park, current_thread_handle},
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
fn task_notification_keeps_zero_and_overwrites_unread_values() {
    let _serial = test_lock();
    init_main();
    let sender = current_thread_handle().unwrap().notification_sender();
    let poll = Some(Duration::ZERO);
    sender.send(u32::MAX).unwrap();
    sender.send(0).unwrap();
    assert_eq!(TaskNotification::wait(poll), Ok(0));
    assert_eq!(
        TaskNotification::wait(poll),
        Err(TaskNotificationError::Timeout)
    );
}

#[test]
fn notification_reservation_isolates_pending_values_and_releases_the_inbox() {
    let _serial = test_lock();
    init_main();
    let sender = TaskNotification::current_sender().unwrap();
    let poll = Some(Duration::ZERO);
    sender.send(7).unwrap();
    assert!(matches!(
        TaskNotification::reserve(),
        Err(TaskNotificationError::Busy)
    ));
    assert_eq!(TaskNotification::wait(poll), Ok(7));

    let inbox = TaskNotification::reserve().unwrap();
    assert_eq!(inbox.notify(42), Ok(None));
    assert_eq!(sender.send(9), Err(TaskNotificationError::Busy));
    assert_eq!(
        TaskNotification::wait(poll),
        Err(TaskNotificationError::Busy)
    );
    assert_eq!(inbox.wait(poll), Ok(42));
    inbox.notify(43).unwrap();
    drop(inbox);
    assert_eq!(
        TaskNotification::wait(poll),
        Err(TaskNotificationError::Timeout)
    );
    sender.send(9).unwrap();
    assert_eq!(TaskNotification::wait(poll), Ok(9));
}

#[test]
fn task_notification_wakes_a_blocked_owner_and_rejects_sends_after_exit() {
    let _serial = test_lock();
    init_main();
    let baseline = testing::park_epoch();
    thread::scope(|scope| {
        let (publish, target) = mpsc::channel();
        let (finish, result) = mpsc::channel();
        let receiver = scope.spawn(move || {
            init_main();
            publish
                .send(TaskNotification::current_sender().unwrap())
                .unwrap();
            finish
                .send(TaskNotification::wait(Some(Duration::from_secs(5))))
                .unwrap();
        });
        let sender = target.recv_timeout(Duration::from_secs(2)).unwrap();
        wait_for_blocked(baseline + 1);
        sender.send(17).unwrap();
        assert_eq!(result.recv_timeout(Duration::from_secs(2)).unwrap(), Ok(17));
        receiver.join().unwrap();
        assert_eq!(sender.send(23), Err(TaskNotificationError::Exited));
    });
}

#[test]
fn notification_from_another_thread_reaches_a_registered_park_before_commit() {
    let _serial = test_lock();
    init_main();
    let sent = Arc::new(AtomicBool::new(false));
    let (publish, registered) = mpsc::channel();
    thread::scope(|scope| {
        let released = Arc::clone(&sent);
        let receiver = scope.spawn(move || {
            init_current(fifo(24));
            let sender = TaskNotification::current_sender().unwrap();
            testing::before_next_park_commit(move || {
                publish.send(sender).unwrap();
                // Do not park in the handshake: that could consume the actual wake.
                let start = Instant::now();
                while !released.load(Ordering::Acquire) {
                    assert!(start.elapsed() < Duration::from_secs(5), "sender stalled");
                    thread::yield_now();
                }
            });
            TaskNotification::wait(Some(Duration::from_secs(5)))
        });
        let sender = registered.recv_timeout(Duration::from_secs(2)).unwrap();
        let delivered = testing::wait_claim_deliveries();
        let send = sender.send_from_isr(17);
        sent.store(true, Ordering::Release);
        assert_eq!(send, Ok(()));
        assert_eq!(testing::wait_claim_deliveries(), delivered + 1);
        assert_eq!(receiver.join().unwrap(), Ok(17));
    });
}

#[test]
fn task_notification_timeout_preserves_value_and_stale_wake_does_not_reach_next_park() {
    let _serial = test_lock();
    init_main();
    const DEADLINE_NS: u64 = 5_000_000_000;
    struct ExpireOnDrop<'a> {
        clock: &'a AtomicU64,
        receiver: thread::Thread,
    }
    impl Drop for ExpireOnDrop<'_> {
        fn drop(&mut self) {
            // Saturation also expires a deadline the receiver has not armed yet.
            self.clock.store(i64::MAX as u64, Ordering::Release);
            self.receiver.unpark();
        }
    }
    let clock = Arc::new(AtomicU64::new(0));
    let baseline = testing::park_epoch();
    thread::scope(|scope| {
        let waiter_clock = Arc::clone(&clock);
        let (publish, target) = mpsc::channel();
        let receiver = scope.spawn(move || {
            init_main();
            publish
                .send(TaskNotification::current_sender().unwrap())
                .unwrap();
            testing::with_monotonic_clock(waiter_clock, || {
                let timeout = TaskNotification::wait(Some(Duration::from_nanos(DEADLINE_NS)));
                let CurrentParkStart::Prepared(mut unrelated) = begin_current_park().unwrap()
                else {
                    panic!("unrelated park already notified");
                };
                let next_deadline = ax_task::time::MonotonicInstant::from_nanos(DEADLINE_NS)
                    .unwrap()
                    .deadline_after(Duration::from_nanos(DEADLINE_NS));
                unrelated.arm_deadline(next_deadline).unwrap();
                let unrelated_timed_out = unrelated.commit().unwrap().deadline_expired();
                let poll = Some(Duration::ZERO);
                (
                    timeout,
                    unrelated_timed_out,
                    TaskNotification::wait(poll),
                    TaskNotification::wait(poll),
                )
            })
        });
        let expiry = ExpireOnDrop {
            clock: &clock,
            receiver: receiver.thread().clone(),
        };
        let sender = target.recv_timeout(Duration::from_secs(2)).unwrap();
        wait_for_blocked(baseline + 1);
        let (published, waiting) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let notifier = scope.spawn(move || {
            init_main();
            testing::before_next_exact_wake(move || {
                published.send(()).unwrap();
                resume.recv().unwrap();
            });
            let baseline = testing::wait_claim_deliveries();
            let sent = sender.send(71);
            (sent, testing::wait_claim_deliveries() - baseline)
        });
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        clock.store(DEADLINE_NS, Ordering::Release);
        receiver.thread().unpark();
        wait_for_blocked(baseline + 2);
        release.send(()).unwrap();
        let delivery = notifier.join().unwrap();
        // Release the unrelated park with its timer before joining the receiver.
        drop(expiry);
        assert_eq!(delivery, (Ok(()), 0), "stale claim reached unrelated park");
        assert_eq!(
            receiver.join().unwrap(),
            (
                Err(TaskNotificationError::Timeout),
                true,
                Ok(71),
                Err(TaskNotificationError::Timeout),
            )
        );
    });
}

#[test]
fn event_group_matches_all_waiters_against_one_snapshot_before_clearing() {
    let _serial = test_lock();
    init_main();
    let group = Arc::new(EventGroup::new(0b100000));
    let baseline = testing::park_epoch();
    thread::scope(|scope| {
        let (completed, results) = mpsc::channel();
        let handles = [
            (0b000011, EventWaitMode::All, true),
            (0b001100, EventWaitMode::Any, true),
            (0b010010, EventWaitMode::Any, false),
        ]
        .map(|(mask, mode, clear)| {
            let group = Arc::clone(&group);
            let completed = completed.clone();
            scope.spawn(move || {
                init_main();
                let result = group.wait(mask, mode, clear, Some(Duration::from_secs(5)));
                completed.send(result).unwrap();
            })
        });
        wait_for_blocked(baseline + 3);
        // Bit 1 overlaps two waiters; bit 4 belongs only to the retaining waiter.
        group.set(0b010111);
        for _ in 0..3 {
            assert_eq!(
                results
                    .recv_timeout(Duration::from_secs(2))
                    .expect("set must wake each waiter before its park deadline"),
                Ok(0b110111),
            );
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });
    assert_eq!(group.bits(), 0b110000);
}

#[test]
fn event_group_zero_timeout_only_checks_retained_bits() {
    let _serial = test_lock();
    init_main();
    let group = EventGroup::new(0x8000_0001);
    let baseline = testing::park_epoch();
    let poll = Some(Duration::ZERO);
    assert_eq!(
        group.wait(0, EventWaitMode::All, true, poll),
        Err(EventGroupError::EmptyMask)
    );
    assert_eq!(
        group.wait(3, EventWaitMode::All, true, poll),
        Err(EventGroupError::Timeout)
    );
    assert_eq!(
        group.wait(3, EventWaitMode::Any, false, poll),
        Ok(0x8000_0001)
    );
    assert_eq!(
        group.wait(3, EventWaitMode::Any, true, poll),
        Ok(0x8000_0001)
    );
    assert_eq!(group.bits(), 0x8000_0000);
    assert_eq!(testing::park_epoch(), baseline);
}

#[test]
fn event_group_arbitrates_set_and_deadline_during_wait_registration() {
    let _serial = test_lock();
    init_main();
    for expired in [false, true] {
        check_event_group_deadline_race(false, expired);
        check_event_group_deadline_race(true, expired);
    }
}

fn check_event_group_deadline_race(already_parked: bool, expired: bool) {
    const DEADLINE_NS: u64 = 1_000_000_000;
    let clock = Arc::new(AtomicU64::new(0));
    let group = EventGroup::new(0b1000);
    let baseline = testing::park_epoch();
    thread::scope(|scope| {
        let (registered, registration) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let waiter_clock = Arc::clone(&clock);
        let group = &group;
        let waiter = scope.spawn(move || {
            init_main();
            if !already_parked {
                testing::before_next_wait_registration(move || {
                    registered.send(()).unwrap();
                    release.recv().unwrap();
                });
            }
            let result = testing::with_monotonic_clock(waiter_clock, || {
                group.wait(
                    1,
                    EventWaitMode::All,
                    true,
                    Some(Duration::from_nanos(DEADLINE_NS)),
                )
            });
            finished.send(result).unwrap();
        });
        let expire_and_wake = || {
            clock.store(DEADLINE_NS, Ordering::Release);
            waiter.thread().unpark();
        };
        let reached_boundary = if already_parked {
            testing::wait_until_blocked(baseline + 1, Duration::from_secs(2))
        } else {
            registration.recv_timeout(Duration::from_secs(2)).is_ok()
        };
        if !reached_boundary {
            drop(resume);
            expire_and_wake();
            panic!("waiter did not reach the expected boundary");
        }
        if expired {
            clock.store(DEADLINE_NS, Ordering::Release);
        }
        testing::with_monotonic_clock(Arc::clone(&clock), || group.set(1));
        if !already_parked {
            resume.send(()).unwrap();
        } else if expired {
            // Deliver the host timer wake only after set has seen the expired
            // registration. No real time needs to elapse to pick the winner.
            waiter.thread().unpark();
        }
        let expected = if expired {
            Err(EventGroupError::Timeout)
        } else {
            Ok(0b1001)
        };
        let received = result.recv_timeout(Duration::from_secs(2));
        if received.is_err() {
            expire_and_wake();
        }
        assert_eq!(received.expect("event wait did not complete"), expected);
        waiter.join().unwrap();
    });
    assert_eq!(group.bits(), if expired { 0b1001 } else { 0b1000 });
    if !already_parked && !expired {
        assert_eq!(testing::park_epoch(), baseline);
    }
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
