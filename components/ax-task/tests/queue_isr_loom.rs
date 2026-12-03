//! Loom models for the Queue publication protocols.
//!
//! Queue's blocking path depends on the OS TaskRuntime, so these models cover
//! the SPSC publication protocols at the same level as the existing inline
//! loom models in `sync/wait_queue.rs`. Each model mirrors one sequence in
//! `src/sync/queue.rs`; `RawSpinLock` and `ThreadWakeHandle` are runtime-owned
//! types that loom cannot instrument, so the models use loom atomics and
//! mutexes while keeping the production ordering.

use loom::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

const CAPACITY: usize = 2;
const ITEMS: usize = 2;

/// Mirrors `Queue::try_push` / `Queue::try_pop`: the producer publishes a
/// slot with a release store to `head`, and the consumer observes it with an
/// acquire load before reading the slot and releasing `tail`.
fn model_spsc_ring_publication() {
    loom::model(|| {
        let slots: Arc<[AtomicUsize; CAPACITY]> =
            Arc::new(core::array::from_fn(|_| AtomicUsize::new(0)));
        let head = Arc::new(AtomicUsize::new(0));
        let tail = Arc::new(AtomicUsize::new(0));
        let producer_lock = Arc::new(Mutex::new(()));
        let consumer_lock = Arc::new(Mutex::new(()));

        let producer = {
            let slots = Arc::clone(&slots);
            let head = Arc::clone(&head);
            let tail = Arc::clone(&tail);
            let producer_lock = Arc::clone(&producer_lock);
            thread::spawn(move || {
                for value in 1..=ITEMS {
                    loop {
                        let guard = producer_lock.lock().unwrap();
                        let current_head = head.load(Ordering::Relaxed);
                        let current_tail = tail.load(Ordering::Acquire);
                        if current_head.wrapping_sub(current_tail) < CAPACITY {
                            slots[current_head % CAPACITY].store(value, Ordering::Relaxed);
                            head.store(current_head.wrapping_add(1), Ordering::Release);
                            drop(guard);
                            break;
                        }
                        drop(guard);
                        thread::yield_now();
                    }
                }
            })
        };

        let consumer = {
            let slots = Arc::clone(&slots);
            let head = Arc::clone(&head);
            let tail = Arc::clone(&tail);
            let consumer_lock = Arc::clone(&consumer_lock);
            thread::spawn(move || {
                for expected in 1..=ITEMS {
                    loop {
                        let guard = consumer_lock.lock().unwrap();
                        let current_tail = tail.load(Ordering::Relaxed);
                        let current_head = head.load(Ordering::Acquire);
                        if current_head != current_tail {
                            let value = slots[current_tail % CAPACITY].load(Ordering::Relaxed);
                            assert_eq!(value, expected, "FIFO order and slot publication");
                            tail.store(current_tail.wrapping_add(1), Ordering::Release);
                            drop(guard);
                            break;
                        }
                        drop(guard);
                        thread::yield_now();
                    }
                }
            })
        };

        producer.join().unwrap();
        consumer.join().unwrap();
        assert_eq!(head.load(Ordering::Acquire), ITEMS);
        assert_eq!(tail.load(Ordering::Acquire), ITEMS);
    });
}

/// Mirrors `WaitSlot::register` / `WaitSlot::notify` /
/// `WaitSlot::unregister`: the notifier may only touch the waiter while its
/// pointer is still published, and `notifier_done` is the handoff that lets
/// the waiter drop its stack record.
fn model_wait_slot_notification_lifetime() {
    loom::model(|| {
        let slot = Arc::new(AtomicUsize::new(0));
        let notifier_done = Arc::new(AtomicBool::new(false));
        let waiter_alive = Arc::new(AtomicBool::new(true));
        let wakes = Arc::new(AtomicUsize::new(0));

        let waiter = {
            let slot = Arc::clone(&slot);
            let notifier_done = Arc::clone(&notifier_done);
            let waiter_alive = Arc::clone(&waiter_alive);
            thread::spawn(move || {
                // register(): publish the stack-owned record.
                slot.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                    .unwrap();
                // unregister(): a failed CAS means the notifier claimed the
                // record and must publish notifier_done before drop.
                if slot
                    .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    while !notifier_done.load(Ordering::Acquire) {
                        thread::yield_now();
                    }
                }
                waiter_alive.store(false, Ordering::Release);
            })
        };

        let notifier = {
            let slot = Arc::clone(&slot);
            let notifier_done = Arc::clone(&notifier_done);
            let waiter_alive = Arc::clone(&waiter_alive);
            let wakes = Arc::clone(&wakes);
            thread::spawn(move || {
                // notify(): claim the published waiter before touching it.
                if slot.swap(0, Ordering::AcqRel) == 1 {
                    assert!(
                        waiter_alive.load(Ordering::Acquire),
                        "notifier must not touch a dropped waiter",
                    );
                    wakes.fetch_add(1, Ordering::Release);
                    notifier_done.store(true, Ordering::Release);
                }
            })
        };

        waiter.join().unwrap();
        notifier.join().unwrap();
        assert!(wakes.load(Ordering::Acquire) <= 1);
    });
}

/// Mirrors `Queue::close` / `Queue::try_push`: the closed flag is published
/// under the producer lock, so a push either observes the flag or completes
/// before `close` returns. A push that could still publish after close
/// returned would queue an element no receiver will ever drain.
fn model_close_commits_before_a_later_push() {
    loom::model(|| {
        let closed = Arc::new(AtomicBool::new(false));
        let close_returned = Arc::new(AtomicBool::new(false));
        let producer_lock = Arc::new(Mutex::new(()));

        let producer = {
            let closed = Arc::clone(&closed);
            let close_returned = Arc::clone(&close_returned);
            let producer_lock = Arc::clone(&producer_lock);
            thread::spawn(move || {
                let guard = producer_lock.lock().unwrap();
                if closed.load(Ordering::Acquire) {
                    return;
                }
                assert!(
                    !close_returned.load(Ordering::Acquire),
                    "a push must not publish after close returned",
                );
                drop(guard);
            })
        };

        let closer = {
            let closed = Arc::clone(&closed);
            let close_returned = Arc::clone(&close_returned);
            let producer_lock = Arc::clone(&producer_lock);
            thread::spawn(move || {
                {
                    let _guard = producer_lock.lock().unwrap();
                    closed.store(true, Ordering::Release);
                }
                close_returned.store(true, Ordering::Release);
            })
        };

        producer.join().unwrap();
        closer.join().unwrap();
    });
}

#[test]
fn spsc_ring_publication_preserves_every_element() {
    model_spsc_ring_publication();
}

#[test]
fn close_commits_before_a_later_push() {
    model_close_commits_before_a_later_push();
}

#[test]
fn wait_slot_notification_does_not_outlive_the_waiter() {
    model_wait_slot_notification_lifetime();
}
