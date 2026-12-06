//! Software-timer acceptance demo for ArceOS on QEMU RV32.
//!
//! One-shot and periodic timers must fire from the `ktimers/0` service task,
//! a stopped timer must not fire again, `reset` must discard the old deadline,
//! and dropping the last handle must not silently cancel an armed timer.

#![no_std]
#![no_main]

use ax_std::{
    println,
    sync::{
        Arc, EventGroup, EventWaitMode,
        atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, SoftwareTimer},
};

const MAIN_PRIORITY: u8 = 10;

fn current_task_id() -> u64 {
    thread::current().id().as_u64().get()
}

fn wait(group: &EventGroup, timeout: Duration) {
    group
        .wait(1, EventWaitMode::Any, false, Some(timeout))
        .expect("software timer did not fire before its test timeout");
}

fn run_one_shot(main_task: u64) {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let callback_task = Arc::new(AtomicU64::new(0));
    let callback_calls = Arc::clone(&calls);
    let callback_task_id = Arc::clone(&callback_task);
    let callback_done = Arc::clone(&done);
    timer
        .start_once(
            Duration::from_millis(20),
            Arc::new(move || {
                callback_calls.fetch_add(1, Ordering::Relaxed);
                callback_task_id.store(current_task_id(), Ordering::Release);
                callback_done.set(1);
            }),
        )
        .expect("start one-shot timer");
    assert!(timer.is_active(), "one-shot must be active after start");
    wait(&done, Duration::from_secs(1));
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert!(!timer.is_active(), "one-shot must be inactive after expiry");
    assert_eq!(timer.deadline(), None);
    thread::sleep(Duration::from_millis(60));
    assert_eq!(
        calls.load(Ordering::Acquire),
        1,
        "one-shot must not fire twice"
    );
    let callback_task = callback_task.load(Ordering::Acquire);
    assert_ne!(
        callback_task, main_task,
        "software-timer callback must run in the timer service task"
    );
    println!("TIMER_ONESHOT_OK main_task={main_task} callback_task={callback_task} calls=1");
}

fn run_periodic(main_task: u64) {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let callback_calls = Arc::clone(&calls);
    let callback_done = Arc::clone(&done);
    timer
        .start_periodic(
            Duration::from_millis(10),
            Arc::new(move || {
                callback_calls.fetch_add(1, Ordering::Relaxed);
                callback_done.set(1);
            }),
        )
        .expect("start periodic timer");
    wait(&done, Duration::from_secs(1));
    thread::sleep(Duration::from_millis(60));
    assert!(timer.stop().expect("stop periodic timer"));
    let stopped = calls.load(Ordering::Acquire);
    assert!(stopped >= 2, "periodic timer must fire repeatedly");
    assert!(!timer.is_active());
    thread::sleep(Duration::from_millis(40));
    assert_eq!(
        calls.load(Ordering::Acquire),
        stopped,
        "stopped timer must not fire again"
    );
    println!("TIMER_PERIODIC_OK main_task={main_task} calls={stopped} stopped_calls={stopped}");
}

fn run_reset() {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let fired = Arc::new(AtomicU32::new(0));
    let callback_fired = Arc::clone(&fired);
    let callback_done = Arc::clone(&done);
    timer
        .start_once(
            Duration::from_millis(200),
            Arc::new(move || {
                callback_fired.store(1, Ordering::Release);
                callback_done.set(1);
            }),
        )
        .expect("start timer before reset");
    let old_deadline = timer.deadline().expect("armed timer has a deadline");
    thread::sleep(Duration::from_millis(30));
    timer.reset().expect("reset one-shot timer");
    let new_deadline = timer.deadline().expect("reset timer has a deadline");
    assert!(
        new_deadline.as_nanos() > old_deadline.as_nanos(),
        "reset must discard the old deadline"
    );
    wait(&done, Duration::from_secs(1));
    assert_eq!(fired.load(Ordering::Acquire), 1);
    assert!(!timer.is_active());
    println!("TIMER_RESET_OK discarded_old_deadline=true");
}

fn run_drop() {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let fired = Arc::new(AtomicU32::new(0));
    let callback_fired = Arc::clone(&fired);
    let callback_done = Arc::clone(&done);
    timer
        .start_once(
            Duration::from_millis(30),
            Arc::new(move || {
                callback_fired.store(1, Ordering::Release);
                callback_done.set(1);
            }),
        )
        .expect("start timer before drop");
    drop(timer);
    wait(&done, Duration::from_secs(1));
    assert_eq!(fired.load(Ordering::Acquire), 1);
    println!("TIMER_DROP_OK fired_after_handle_drop=true");
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    thread::set_current_policy(ax_std::thread::SchedPolicy::Fifo {
        priority: MAIN_PRIORITY,
    })
    .expect("set main FIFO policy");
    let main_task = current_task_id();

    run_one_shot(main_task);
    run_periodic(main_task);
    run_reset();
    run_drop();
    println!("QEMU_RV32_TIMER_OK");
}
