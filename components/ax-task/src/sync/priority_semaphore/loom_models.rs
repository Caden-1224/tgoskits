//! Loom models for PrioritySemaphore's permit handoff protocol.
//!
//! The models use the production `OrderedWaiters` selection core inside a
//! loom mutex, so a change to priority ordering or timeout removal is exercised
//! under loom schedules rather than reproduced by the test.

use loom::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use crate::sync::priority_order::OrderedWaiters;

struct State {
    permits: usize,
    waiters: OrderedWaiters<(u8, usize)>,
}

#[test]
fn grant_and_timeout_cannot_both_win() {
    loom::model(|| {
        let state = Arc::new(Mutex::new(State {
            permits: 0,
            waiters: OrderedWaiters::new(),
        }));
        let granted = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));

        let waiter = {
            let state = Arc::clone(&state);
            let granted = Arc::clone(&granted);
            let timed_out = Arc::clone(&timed_out);
            thread::spawn(move || {
                let mut guard = state.lock().unwrap();
                if guard.permits == 0 {
                    let sequence = guard.waiters.push((10u8, 1));
                    drop(guard);
                    let mut guard = state.lock().unwrap();
                    if guard.waiters.remove(sequence).is_some() {
                        timed_out.store(true, Ordering::Release);
                    } else {
                        granted.store(true, Ordering::Release);
                    }
                } else {
                    guard.permits -= 1;
                    granted.store(true, Ordering::Release);
                }
            })
        };
        let releaser = {
            let state = Arc::clone(&state);
            thread::spawn(move || {
                let mut guard = state.lock().unwrap();
                if guard
                    .waiters
                    .pop_highest_by(|(priority, _)| *priority)
                    .is_some()
                {
                    // The permit is transferred directly to the selected waiter.
                } else {
                    guard.permits += 1;
                }
            })
        };

        waiter.join().unwrap();
        releaser.join().unwrap();
        let state = state.lock().unwrap();
        if timed_out.load(Ordering::Acquire) {
            assert_eq!(
                state.permits, 1,
                "a timed-out waiter must leave the released permit available"
            );
            assert!(!granted.load(Ordering::Acquire));
        } else {
            assert_eq!(state.permits, 0, "a granted waiter must consume the permit");
            assert!(granted.load(Ordering::Acquire));
        }
    });
}

#[test]
fn released_permit_goes_to_the_highest_priority_visible_waiter() {
    loom::model(|| {
        const HIGH: usize = 1;
        const LOW: usize = 2;

        let state = Arc::new(Mutex::new(State {
            permits: 0,
            waiters: OrderedWaiters::new(),
        }));
        let registered = Arc::new(AtomicUsize::new(0));
        let selected = Arc::new(AtomicUsize::new(0));
        let snapshot = Arc::new(AtomicUsize::new(0));

        let high = {
            let state = Arc::clone(&state);
            let registered = Arc::clone(&registered);
            thread::spawn(move || {
                let mut state = state.lock().unwrap();
                state.waiters.push((10u8, HIGH));
                registered.fetch_or(1 << 0, Ordering::Release);
            })
        };
        let low = {
            let state = Arc::clone(&state);
            let registered = Arc::clone(&registered);
            thread::spawn(move || {
                let mut state = state.lock().unwrap();
                state.waiters.push((1u8, LOW));
                registered.fetch_or(1 << 1, Ordering::Release);
            })
        };
        let releaser = {
            let state = Arc::clone(&state);
            let selected = Arc::clone(&selected);
            let snapshot = Arc::clone(&snapshot);
            thread::spawn(move || {
                let mut guard = state.lock().unwrap();
                snapshot.store(registered.load(Ordering::Acquire), Ordering::Release);
                if let Some((_, id)) = guard.waiters.pop_highest_by(|(priority, _)| *priority) {
                    selected.store(id, Ordering::Release);
                } else {
                    guard.permits += 1;
                }
            })
        };

        high.join().unwrap();
        low.join().unwrap();
        releaser.join().unwrap();

        let snapshot = snapshot.load(Ordering::Acquire);
        let selected = selected.load(Ordering::Acquire);
        if snapshot & (1 << 0) != 0 {
            assert_eq!(selected, HIGH);
        } else if snapshot & (1 << 1) != 0 {
            assert_eq!(selected, LOW);
        }
    });
}
