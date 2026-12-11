use std::{sync::mpsc::sync_channel, thread};

use super::*;

fn registration() -> IrqWaitRegistration {
    crate::testing::init_current_thread(crate::sched::SchedulePolicy::default()).unwrap();
    IrqWaitRegistration::new(crate::testing::current_handle().unwrap().wake_handle())
}

fn register<'a>(cell: &'a IrqWaitCell, registration: &IrqWaitRegistration) -> IrqWaitToken<'a> {
    let IrqRegisterResult::Registered(token) = cell.register(registration) else {
        panic!("expected to publish an unoccupied registration");
    };
    token
}

#[test]
fn old_detach_excludes_republication_until_it_returns() {
    let cell = IrqWaitCell::new();
    let registration = registration();
    let token = register(&cell, &registration);
    let generation = token.generation();
    thread::scope(|scope| {
        let (at_remove, removing) = sync_channel(0);
        let (resume, resumed) = sync_channel(0);
        let old = scope.spawn(|| {
            cell.detach(token, move || {
                at_remove.send(()).unwrap();
                resumed.recv().unwrap();
            })
        });
        removing.recv().unwrap();
        let notified = cell.notify();
        let reuse = cell.register(&registration);
        resume.send(()).unwrap();
        let drain = old.join().unwrap();
        assert_eq!(notified, IrqNotifyResult::Notified);
        assert!(matches!(reuse, IrqRegisterResult::Occupied));
        drain.finish();
    });
    let next = register(&cell, &registration);
    assert!(next.generation() > generation);
    next.detach().finish();
}

#[test]
fn detach_drains_a_notifier_that_has_only_taken_the_cell_owner() {
    let cell = IrqWaitCell::new();
    let registration = registration();
    let token = register(&cell, &registration);
    thread::scope(|scope| {
        let (claimed, claim) = sync_channel(0);
        let (resume, resumed) = sync_channel(0);
        let cell_ref = &cell;
        let notifier = scope.spawn(move || {
            cell_ref.notify_claimed(IRQ_NOTIFY_CAS_BUDGET, || {
                claimed.send(()).unwrap();
                resumed.recv().unwrap();
            })
        });
        claim.recv().unwrap();
        let drain = token.detach();
        let quiescent = drain.is_quiescent();
        let reuse = cell.register(&registration);
        resume.send(()).unwrap();
        assert_eq!(notifier.join().unwrap(), IrqNotifyResult::Notified);
        assert!(!quiescent);
        assert!(matches!(reuse, IrqRegisterResult::Occupied));
        drain.finish();
    });
    register(&cell, &registration).detach().finish();
}

#[test]
fn displaced_notifier_cannot_clear_a_new_notification_slot() {
    let cell = IrqWaitCell::new();
    let first = registration();
    let second = registration();
    let first_token = register(&cell, &first);
    thread::scope(|scope| {
        let (claimed, claim) = sync_channel(0);
        let (resume, resumed) = sync_channel(0);
        let cell_ref = &cell;
        let old = scope.spawn(move || {
            cell_ref.notify_claimed(IRQ_NOTIFY_CAS_BUDGET, || {
                claimed.send(()).unwrap();
                resumed.recv().unwrap();
            })
        });
        claim.recv().unwrap();
        assert_eq!(cell.notify_claimed(0, || {}), IrqNotifyResult::Pending);
        assert!(matches!(
            cell.register(&second),
            IrqRegisterResult::ConsumedPending
        ));
        let second_token = register(&cell, &second);
        let (claimed_new, claim_new) = sync_channel(0);
        let (resume_new, resumed_new) = sync_channel(0);
        let new = scope.spawn(move || {
            cell_ref.notify_claimed(IRQ_NOTIFY_CAS_BUDGET, || {
                claimed_new.send(()).unwrap();
                resumed_new.recv().unwrap();
            })
        });
        claim_new.recv().unwrap();
        resume.send(()).unwrap();
        let old_result = old.join();
        let slot = cell.waiter.load(Ordering::Acquire);
        let extra = cell.notify();
        resume_new.send(()).unwrap();
        assert_eq!(old_result.unwrap(), IrqNotifyResult::Notified);
        assert!(is_notifying(slot), "the old cleanup replaced the new slot");
        assert_eq!(extra, IrqNotifyResult::Pending);
        assert_eq!(new.join().unwrap(), IrqNotifyResult::Notified);
        assert!(cell.is_pending());
        first_token.detach().finish();
        second_token.detach().finish();
    });
}
