//! Software-timer acceptance demo for ArceOS on QEMU RV32.
//!
//! One-shot and periodic timers must fire from the `ktimers/0` service task,
//! a stopped timer must not fire again, `reset` must discard the old deadline,
//! and dropping the last handle must not silently cancel an armed timer.

#![no_std]
#![no_main]

use ax_std::{
    os::arceos::modules::ax_hal::time::monotonic_time_nanos,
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
    let callback_fifo = Arc::new(AtomicU32::new(0));
    let callback_calls = Arc::clone(&calls);
    let callback_task_id = Arc::clone(&callback_task);
    let callback_service_priority = Arc::clone(&callback_fifo);
    let callback_done = Arc::clone(&done);
    timer
        .start_once(
            Duration::from_millis(20),
            Arc::new(move || {
                callback_calls.fetch_add(1, Ordering::Relaxed);
                callback_task_id.store(current_task_id(), Ordering::Release);
                callback_service_priority.store(
                    match thread::get_current_policy() {
                        Ok(thread::SchedPolicy::Fifo { priority }) => u32::from(priority),
                        _ => 0,
                    },
                    Ordering::Release,
                );
                callback_done.set(1);
            }),
        )
        .expect("start one-shot timer");
    assert!(timer.is_active(), "one-shot must be active after start");
    wait(&done, Duration::from_secs(1));
    assert_eq!(calls.load(Ordering::Acquire), 1);
    thread::sleep(Duration::from_millis(60));
    assert!(!timer.is_active(), "one-shot must be inactive after expiry");
    assert_eq!(timer.deadline(), None);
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
    let callback_fifo = callback_fifo.load(Ordering::Acquire);
    assert_eq!(
        callback_fifo, 1,
        "software-timer callback must run in the ktimers FIFO-1 service task"
    );
    println!(
        "TIMER_ONESHOT_OK main_task={main_task} callback_task={callback_task} \
         callback_fifo={callback_fifo} calls=1"
    );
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
    let after_stop = calls.load(Ordering::Acquire);
    assert_eq!(after_stop, stopped, "stopped timer must not fire again");
    println!(
        "TIMER_PERIODIC_OK main_task={main_task} calls={stopped} stopped_calls={after_stop} \
         stop_suppressed=true"
    );
}

fn run_reset() {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let fired = Arc::new(AtomicU32::new(0));
    let fired_at = Arc::new(AtomicU64::new(0));
    let callback_fired = Arc::clone(&fired);
    let callback_fired_at = Arc::clone(&fired_at);
    let callback_done = Arc::clone(&done);
    timer
        .start_once(
            Duration::from_millis(200),
            Arc::new(move || {
                callback_fired.store(1, Ordering::Release);
                callback_fired_at.store(monotonic_time_nanos(), Ordering::Release);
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
    let fired_at = fired_at.load(Ordering::Acquire);
    assert!(
        fired_at >= new_deadline.as_nanos(),
        "reset callback ran before the replacement deadline"
    );
    thread::sleep(Duration::from_millis(20));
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

fn run_stop_while_callback_runs() {
    let timer = SoftwareTimer::new();
    let entered = Arc::new(EventGroup::new(0));
    let release = Arc::new(EventGroup::new(0));
    let finished = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let elapsed_ns = Arc::new(AtomicU64::new(0));
    let callback_entered = Arc::clone(&entered);
    let callback_release = Arc::clone(&release);
    let callback_finished = Arc::clone(&finished);
    let callback_calls = Arc::clone(&calls);
    let callback_elapsed = Arc::clone(&elapsed_ns);
    timer
        .start_periodic(
            Duration::from_millis(10),
            Arc::new(move || {
                let start = monotonic_time_nanos();
                callback_calls.fetch_add(1, Ordering::Relaxed);
                callback_entered.set(1);
                wait(&callback_release, Duration::from_secs(1));
                callback_elapsed.store(monotonic_time_nanos() - start, Ordering::Release);
                callback_finished.set(1);
            }),
        )
        .expect("start periodic timer");
    wait(&entered, Duration::from_secs(1));
    assert!(
        timer.stop().expect("stop running callback"),
        "stop must report the executing arm"
    );
    release.set(1);
    wait(&finished, Duration::from_secs(1));
    thread::sleep(Duration::from_millis(40));
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert!(!timer.is_active());
    assert!(elapsed_ns.load(Ordering::Acquire) > 0);
    println!("TIMER_STOP_RUNNING_OK calls=1 stopped_running_callback=true");
}

fn run_periodic_drop() {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let callback_calls = Arc::clone(&calls);
    let callback_done = Arc::clone(&done);
    timer
        .start_periodic(
            Duration::from_millis(10),
            Arc::new(move || {
                let count = callback_calls.fetch_add(1, Ordering::Relaxed) + 1;
                if count >= 2 {
                    callback_done.set(1);
                }
            }),
        )
        .expect("start periodic timer before drop");
    drop(timer);
    wait(&done, Duration::from_secs(1));
    let before = calls.load(Ordering::Acquire);
    thread::sleep(Duration::from_millis(30));
    let after = calls.load(Ordering::Acquire);
    assert!(before >= 2);
    assert!(
        after > before,
        "dropping the last handle must not cancel a periodic timer"
    );
    println!(
        "TIMER_PERIODIC_DROP_OK fired_after_handle_drop=true calls_before={before} \
         calls_after={after}"
    );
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
    run_stop_while_callback_runs();
    run_reset();
    run_drop();
    run_periodic_drop();
    if cfg!(feature = "esp32p4") {
        println!("P4_TIMER_OK");
    } else {
        println!("QEMU_RV32_TIMER_OK");
    }
}
