//! Loom models for PriorityWaitQueue's waiter publication and selection
//! protocol.
//!
//! The models wrap the production `OrderedWaiters` selection core in a loom
//! mutex. Registration, notification selection, and timeout removal therefore
//! execute the real ordering implementation while loom explores the
//! surrounding atomic publication schedules.

use loom::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use crate::sync::priority_order::OrderedWaiters;

#[test]
fn priority_notification_selects_the_highest_visible_waiter() {
    loom::model(|| {
        const HIGH: usize = 1;
        const LOW: usize = 2;

        let waiters = Arc::new(Mutex::new(OrderedWaiters::new()));
        let registered = Arc::new(AtomicUsize::new(0));
        let snapshot = Arc::new(AtomicUsize::new(0));
        let selected = Arc::new(AtomicUsize::new(0));

        let high = {
            let waiters = Arc::clone(&waiters);
            let registered = Arc::clone(&registered);
            thread::spawn(move || {
                let mut waiters = waiters.lock().unwrap();
                waiters.push((10u8, HIGH));
                registered.fetch_or(1 << 0, Ordering::Release);
            })
        };
        let low = {
            let waiters = Arc::clone(&waiters);
            let registered = Arc::clone(&registered);
            thread::spawn(move || {
                let mut waiters = waiters.lock().unwrap();
                waiters.push((1u8, LOW));
                registered.fetch_or(1 << 1, Ordering::Release);
            })
        };
        let notifier = {
            let waiters = Arc::clone(&waiters);
            let registered = Arc::clone(&registered);
            let snapshot = Arc::clone(&snapshot);
            let selected = Arc::clone(&selected);
            thread::spawn(move || {
                let mut waiters = waiters.lock().unwrap();
                snapshot.store(registered.load(Ordering::Acquire), Ordering::Release);
                if let Some((_, id)) = waiters.pop_highest_by(|(priority, _)| *priority) {
                    selected.store(id, Ordering::Release);
                }
            })
        };

        high.join().unwrap();
        low.join().unwrap();
        notifier.join().unwrap();

        let snapshot = snapshot.load(Ordering::Acquire);
        let selected = selected.load(Ordering::Acquire);
        let high_visible = snapshot & (1 << 0) != 0;
        let low_visible = snapshot & (1 << 1) != 0;
        if high_visible {
            assert_eq!(
                selected, HIGH,
                "the higher-priority visible waiter must win"
            );
        } else if low_visible {
            assert_eq!(selected, LOW);
        } else {
            assert_eq!(selected, 0);
        }
    });
}

#[test]
fn notification_generation_closes_the_priority_enqueue_window() {
    loom::model(|| {
        const READY: usize = 1;
        const RETRY: usize = 2;
        const QUEUED: usize = 3;
        const WOKEN: usize = 4;

        let generation = Arc::new(AtomicUsize::new(0));
        let condition = Arc::new(AtomicBool::new(false));
        let waiters = Arc::new(Mutex::new(OrderedWaiters::new()));
        let waiter_state = Arc::new(AtomicUsize::new(0));
        let woken = Arc::new(AtomicBool::new(false));

        let waiter = {
            let generation = Arc::clone(&generation);
            let condition = Arc::clone(&condition);
            let waiters = Arc::clone(&waiters);
            let waiter_state = Arc::clone(&waiter_state);
            thread::spawn(move || {
                let observed = generation.load(Ordering::Acquire);
                if condition.load(Ordering::Acquire) {
                    waiter_state.store(READY, Ordering::Release);
                    return;
                }
                let mut waiters = waiters.lock().unwrap();
                if generation.load(Ordering::Acquire) != observed {
                    waiter_state.store(RETRY, Ordering::Release);
                } else {
                    waiters.push((10u8, 1));
                    waiter_state.store(QUEUED, Ordering::Release);
                }
            })
        };
        let notifier = {
            let generation = Arc::clone(&generation);
            let condition = Arc::clone(&condition);
            let waiters = Arc::clone(&waiters);
            let waiter_state = Arc::clone(&waiter_state);
            let woken = Arc::clone(&woken);
            thread::spawn(move || {
                let mut waiters = waiters.lock().unwrap();
                condition.store(true, Ordering::Release);
                generation.fetch_add(1, Ordering::Release);
                if waiters.pop_highest_by(|(priority, _)| *priority).is_some() {
                    waiter_state.store(WOKEN, Ordering::Release);
                    woken.store(true, Ordering::Release);
                }
            })
        };

        waiter.join().unwrap();
        notifier.join().unwrap();

        match waiter_state.load(Ordering::Acquire) {
            QUEUED => assert!(
                woken.load(Ordering::Acquire),
                "a waiter published before notification must be selected"
            ),
            RETRY => assert!(
                !woken.load(Ordering::Acquire),
                "a waiter must not be selected after observing a generation change"
            ),
            WOKEN => {}
            READY => assert!(!woken.load(Ordering::Acquire)),
            _ => panic!("waiter must reach one of the modeled outcomes"),
        }
    });
}

#[test]
fn timeout_removal_and_notification_are_mutually_exclusive() {
    loom::model(|| {
        let waiters = Arc::new(Mutex::new(OrderedWaiters::new()));
        let notified = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));

        let waiter = {
            let waiters = Arc::clone(&waiters);
            let timed_out = Arc::clone(&timed_out);
            thread::spawn(move || {
                let mut guard = waiters.lock().unwrap();
                let sequence = guard.push((10u8, 1));
                drop(guard);
                let mut guard = waiters.lock().unwrap();
                if guard.remove(sequence).is_some() {
                    timed_out.store(true, Ordering::Release);
                }
            })
        };
        let notifier = {
            let waiters = Arc::clone(&waiters);
            let notified = Arc::clone(&notified);
            thread::spawn(move || {
                let mut waiters = waiters.lock().unwrap();
                if waiters.pop_highest_by(|(priority, _)| *priority).is_some() {
                    notified.store(true, Ordering::Release);
                }
            })
        };

        waiter.join().unwrap();
        notifier.join().unwrap();
        assert!(
            !(notified.load(Ordering::Acquire) && timed_out.load(Ordering::Acquire)),
            "notification and timeout must not both win"
        );
    });
}
