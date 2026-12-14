//! Task-context RTOS handoffs on the P4 scheduler.

use ax_std::{
    println,
    sync::{Arc, EventGroup, EventWaitMode, PrioritySemaphore, Queue, TaskNotification},
    thread::{self, SchedPolicy},
    time::Duration,
};

pub(super) fn run() {
    let queue = Arc::new(Queue::<u32, 1>::new());
    let permits = Arc::new(PrioritySemaphore::new(0));
    let events = Arc::new(EventGroup::new(0));
    let notify = TaskNotification::current_sender().unwrap();
    let worker_queue = queue.clone();
    let worker_permits = permits.clone();
    let worker_events = events.clone();
    let timeout = Duration::from_secs(1);
    // The higher-priority caller reaches each wait before the worker can signal it.
    let worker = thread::Builder::new()
        .policy(SchedPolicy::Fifo { priority: 1 })
        .spawn(move || {
            worker_queue.send(42, Some(timeout)).unwrap();
            worker_permits.up().unwrap();
            worker_events.set(1);
            worker_events.set(2);
            notify.send(17).unwrap();
        })
        .unwrap();

    assert_eq!(queue.recv(Some(timeout)).unwrap(), 42);
    permits.down_timeout(timeout).unwrap();
    assert!(!permits.try_down(), "one release grants exactly one permit");
    assert_eq!(
        events
            .wait(3, EventWaitMode::All, true, Some(timeout))
            .unwrap(),
        3
    );
    assert_eq!(
        events.bits(),
        0,
        "successful wait clears the requested bits"
    );
    assert_eq!(TaskNotification::wait(Some(timeout)).unwrap(), 17);
    worker.join().unwrap();
    println!("P4_RTOS_PRIMITIVES_OK");
}
