//! Application-level scheduling policy demo for QEMU RV64.

use std::sync::{Arc, Mutex};

#[cfg(feature = "arceos")]
use ax_std as _;
use ax_std::{
    os::arceos::api::{
        ApiError,
        task::{ax_set_current_deadline, ax_set_current_priority},
    },
    thread::{self, SchedPolicy},
};

fn main() {
    let default_policy = thread::get_current_policy().expect("read default policy");
    println!("POLICY_DEFAULT={default_policy:?}");

    ax_set_current_priority(5).expect("set Fair nice 5");
    assert_eq!(
        thread::get_current_policy().expect("read Fair nice policy"),
        SchedPolicy::Fair { nice: 5 }
    );
    ax_set_current_priority(0).expect("restore Fair nice 0");
    println!("PRIORITY_SET={:?}", SchedPolicy::Fair { nice: 5 });

    let round_robin = SchedPolicy::RoundRobin {
        priority: 3,
        quantum_ms: 7,
    };
    thread::set_current_policy(round_robin).expect("set RoundRobin");
    assert_eq!(
        thread::get_current_policy().expect("read RoundRobin"),
        round_robin
    );
    println!("POLICY_RR={round_robin:?}");

    assert!(
        thread::set_current_policy(SchedPolicy::Fifo { priority: 0 }).is_err(),
        "priority 0 must be rejected",
    );
    println!("POLICY_INVALID=rejected");

    assert_eq!(
        ax_set_current_deadline(1_000_000, 2_000_000, 4_000_000, 0),
        Err(ApiError::OperationNotSupported),
        "a non-Deadline task must reject deadline parameters",
    );
    println!("DEADLINE_MISMATCH_REJECTED=ok");

    let monitor = SchedPolicy::Fifo { priority: 99 };
    thread::set_current_policy(monitor).expect("set monitor FIFO 99");
    assert_eq!(
        thread::get_current_policy().expect("read monitor policy"),
        monitor
    );
    assert!(
        ax_set_current_priority(0).is_err(),
        "ax_set_current_priority must reject non-Fair tasks",
    );
    println!("PRIORITY_FIFO_REJECTED=ok");
    println!("POLICY_MONITOR={monitor:?}");

    let order = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for (name, priority) in [("low", 1u8), ("mid", 5u8), ("high", 10u8)] {
        let order = Arc::clone(&order);
        let handle = thread::Builder::new()
            .name(String::from(name))
            .policy(SchedPolicy::Fifo { priority })
            .spawn(move || {
                assert_eq!(
                    thread::get_current_policy().expect("read task policy"),
                    SchedPolicy::Fifo { priority },
                );
                order.lock().expect("lock order").push(priority);
            })
            .expect("spawn FIFO task");
        handles.push(handle);
    }
    for handle in handles {
        handle.join().expect("join FIFO task");
    }
    let order = order.lock().expect("lock order");
    println!("TASK_ORDER={order:?}");
    assert_eq!(*order, [10, 5, 1], "FIFO tasks must run in priority order");
    drop(order);

    let deadline = SchedPolicy::Deadline {
        runtime_ns: 1_000_000,
        deadline_ns: 10_000_000,
        period_ns: 10_000_000,
        flags: 0,
    };
    thread::Builder::new()
        .name(String::from("deadline"))
        .policy(deadline)
        .spawn(move || {
            assert_eq!(
                thread::get_current_policy().expect("read Deadline policy"),
                deadline,
            );
            thread::set_current_deadline(2_000_000, 20_000_000, 20_000_000, 0)
                .expect("update Deadline reservation");
            let updated = thread::get_current_policy().expect("read updated Deadline policy");
            println!("DEADLINE_POLICY={updated:?}");
            assert_eq!(
                updated,
                SchedPolicy::Deadline {
                    runtime_ns: 2_000_000,
                    deadline_ns: 20_000_000,
                    period_ns: 20_000_000,
                    flags: 0,
                },
            );
        })
        .expect("spawn Deadline task")
        .join()
        .expect("join Deadline task");
    println!("DEADLINE_TASK_OK");

    thread::set_current_policy(SchedPolicy::Fair { nice: 0 }).expect("restore Fair");
    println!("POLICY_DEMO_OK");
}
