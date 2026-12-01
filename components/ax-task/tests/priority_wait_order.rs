extern crate alloc;

use alloc::rc::Rc;
use core::cell::Cell;

use ax_task::{
    sched::{FairMode, Nice, SchedulePolicy},
    sync::priority_order::{OrderedWaiters, priority_from_policy},
};

struct TestWaiter {
    id: &'static str,
    priority: Rc<Cell<u8>>,
}

impl TestWaiter {
    fn new(id: &'static str, priority: u8) -> Self {
        Self {
            id,
            priority: Rc::new(Cell::new(priority)),
        }
    }
}

fn waiter(id: &'static str, priority: u8) -> TestWaiter {
    TestWaiter::new(id, priority)
}

#[test]
fn higher_priority_runs_before_an_older_lower_priority_waiter() {
    let mut waiters = OrderedWaiters::new();
    waiters.push(waiter("low", 1));
    waiters.push(waiter("high", 10));

    assert_eq!(
        waiters
            .pop_highest_by(|waiter| waiter.priority.get())
            .map(|waiter| waiter.id),
        Some("high"),
    );
    assert_eq!(
        waiters
            .pop_highest_by(|waiter| waiter.priority.get())
            .map(|waiter| waiter.id),
        Some("low"),
    );
    assert!(
        waiters
            .pop_highest_by(|waiter| waiter.priority.get())
            .is_none()
    );
}

#[test]
fn equal_priority_waiters_keep_fifo_order() {
    let mut waiters = OrderedWaiters::new();
    waiters.push(waiter("first", 5));
    waiters.push(waiter("second", 5));
    waiters.push(waiter("third", 5));

    let mut order = alloc::vec::Vec::new();
    while let Some(waiter) = waiters.pop_highest_by(|waiter| waiter.priority.get()) {
        order.push(waiter.id);
    }
    assert_eq!(order, ["first", "second", "third"]);
}

#[test]
fn priority_change_before_notification_reorders_selection() {
    let mut waiters = OrderedWaiters::new();
    let low = waiter("low", 1);
    waiters.push(waiter("high", 10));
    // The first waiter's policy changes while it is blocked in the queue.
    let low_priority = Rc::clone(&low.priority);
    waiters.push(low);
    low_priority.set(20);

    assert_eq!(
        waiters
            .pop_highest_by(|waiter| waiter.priority.get())
            .map(|waiter| waiter.id),
        Some("low"),
    );
}

#[test]
fn timed_out_waiter_is_removed_and_cannot_be_woken() {
    let mut waiters = OrderedWaiters::new();
    let timed_out = waiters.push(waiter("timed-out", 10));
    waiters.push(waiter("waiting", 1));

    assert!(waiters.remove(timed_out).is_some());
    assert!(waiters.remove(timed_out).is_none());
    assert_eq!(
        waiters
            .pop_highest_by(|waiter| waiter.priority.get())
            .map(|waiter| waiter.id),
        Some("waiting"),
    );
}

#[test]
fn wake_winner_cannot_be_removed_by_a_late_timeout() {
    let mut waiters = OrderedWaiters::new();
    let selected = waiters.push(waiter("selected", 10));

    assert_eq!(
        waiters
            .pop_highest_by(|waiter| waiter.priority.get())
            .map(|waiter| waiter.id),
        Some("selected"),
    );
    assert!(waiters.remove(selected).is_none());
}

#[test]
fn fifo_policy_still_takes_the_oldest_waiter() {
    let mut waiters = OrderedWaiters::new();
    waiters.push(waiter("first", 1));
    waiters.push(waiter("second", 99));

    assert_eq!(waiters.pop_oldest().map(|waiter| waiter.id), Some("first"));
}

#[test]
fn fair_nice_values_follow_the_scheduler_priority_order() {
    let high = priority_from_policy(SchedulePolicy::Fair {
        nice: Nice::new(-20).unwrap(),
        mode: FairMode::Normal,
    });
    let normal = priority_from_policy(SchedulePolicy::Fair {
        nice: Nice::ZERO,
        mode: FairMode::Normal,
    });
    let low = priority_from_policy(SchedulePolicy::Fair {
        nice: Nice::LOWEST,
        mode: FairMode::Normal,
    });

    assert!(
        high > normal && normal > low,
        "nice must not invert wake order: high={high} normal={normal} low={low}"
    );
}
