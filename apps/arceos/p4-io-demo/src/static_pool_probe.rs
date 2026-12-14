//! Static task storage acceptance in the same SMP image as the other stages.

extern crate alloc;

use core::{
    alloc::Layout,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use ax_alloc::static_task_pool::{CAPACITY_BYTES, contains_address, heap_activity, slot_available};
use ax_runtime::{
    hal::{percpu::this_cpu_id, time::monotonic_time},
    task::{
        runtime::RuntimeStatus,
        sched::{CpuId, RtPriority},
        sync::{TaskNotification, TaskNotificationError},
        thread::{TaskError, ThreadHandle, ThreadState, ThreadWakeBatch},
    },
    thread::spawn_static,
};
use ax_std::{println, thread::sleep};

const TOKEN: u32 = 0x4854;
const PRIORITY: u8 = 24;
static STACK_POINTER: AtomicUsize = AtomicUsize::new(0);

fn worker() {
    assert_eq!(this_cpu_id(), 1);
    let sp: usize;
    // SAFETY: this only samples the current frame's stack pointer.
    unsafe { core::arch::asm!("mv {}, sp", out(reg) sp, options(nomem, nostack)) };
    assert!(sp.is_multiple_of(16));
    STACK_POINTER.store(sp, Ordering::Release);
    assert_eq!(TaskNotification::wait(None), Ok(TOKEN));
    assert_eq!(this_cpu_id(), 1);
}

fn start_named(name: &'static str) -> Result<ThreadHandle, TaskError> {
    spawn_static(
        name,
        CpuId::new(1),
        RtPriority::new(PRIORITY).unwrap(),
        worker,
    )
}

fn start() -> Result<ThreadHandle, TaskError> {
    start_named("p4-static-pool")
}

fn until(mut done: impl FnMut() -> bool) {
    let start = monotonic_time();
    while !done() {
        assert!(
            monotonic_time() - start < Duration::from_secs(2),
            "static task pool: phase timed out"
        );
        // Allow the task-work service (which may be on this CPU) to reclaim.
        sleep(Duration::from_millis(1));
    }
}

fn expect_occupied() {
    assert!(
        matches!(start(), Err(TaskError::ThreadBusy)),
        "static task pool was reused too early"
    );
}

fn wait_for_park(handle: &ThreadHandle) -> usize {
    until(|| handle.state() == ThreadState::Blocked);
    let sp = STACK_POINTER.load(Ordering::Acquire);
    assert!(
        contains_address(sp),
        "stack must be backed by the static pool"
    );
    sp
}

fn assert_heap_round_trip(run: impl FnOnce()) {
    let before = heap_activity();
    run();
    let after = heap_activity();
    assert_eq!(
        (
            after.0.wrapping_sub(before.0),
            after.1.wrapping_sub(before.1)
        ),
        (1, 1)
    );
}

fn heap_positive_control() {
    let heap = ax_alloc::global_allocator();
    let layout = Layout::new::<usize>();
    assert_heap_round_trip(|| {
        let pointer = heap.alloc(layout).expect("ordinary heap allocation");
        heap.dealloc(pointer, layout);
    });
    assert_heap_round_trip(|| {
        // SAFETY: this layout is nonempty; the returned allocation is
        // returned exactly once with the same layout.
        unsafe {
            let pointer = alloc::alloc::alloc(layout);
            assert!(!pointer.is_null());
            assert!(!contains_address(pointer.addr()));
            alloc::alloc::dealloc(pointer, layout);
        }
    });
    assert_heap_round_trip(|| {
        let kind = ax_alloc::UsageKind::Global;
        let address = heap
            .alloc_pages(1, 4096, kind)
            .expect("ordinary page allocation");
        heap.dealloc_pages(address, 1, kind);
    });
}

pub(super) fn run() {
    assert_eq!(this_cpu_id(), 0);
    heap_positive_control();
    let before = heap_activity();
    // The name fits by itself, but not together with the stack. Exercise
    // partial construction rollback through the production spawn path.
    const LONG_NAME: &str = match core::str::from_utf8(&[b'x'; CAPACITY_BYTES / 2]) {
        Ok(name) => name,
        Err(_) => panic!("invalid probe name"),
    };
    assert!(
        matches!(start_named(LONG_NAME), Err(TaskError::RuntimeFailure(status))
        if status == RuntimeStatus::NoMemory as u32)
    );
    assert!(slot_available());
    let task = start().expect("create static task");
    let old_id = task.id();
    let stack = wait_for_park(&task);
    expect_occupied();
    let sender = task.notification_sender();
    let mut batch = ThreadWakeBatch::new();
    assert!(batch.push(task.wake_handle()));

    // CPU0 notifies the parked CPU1 task. Leave an independent wake queued
    // on CPU0 across exit, so the batch retains its transferred references.
    sender.send(TOKEN).expect("cross-core notification");
    until(|| task.state() == ThreadState::Exited);
    assert_eq!(task.join(), Ok(0));
    assert_eq!(sender.send(TOKEN), Err(TaskNotificationError::Exited));
    drop(sender);
    // The pending wake is now the sole deliberately retained owner.
    expect_occupied();
    assert_eq!(batch.wake_all(), 1);

    // No fixed sleep stands in for reaping: the slot is the ownership gate.
    let mut reused = None;
    until(|| match start() {
        Ok(task) => {
            reused = Some(task);
            true
        }
        Err(TaskError::ThreadBusy) => false,
        Err(err) => panic!("static task pool: reuse failed: {err}"),
    });
    let task = reused.unwrap();
    assert_ne!(task.id(), old_id);
    assert_eq!(wait_for_park(&task), stack);
    let weak = task.downgrade();
    task.notification_sender().send(TOKEN).unwrap();
    until(|| task.state() == ThreadState::Exited);
    assert_eq!(task.join(), Ok(0));
    until(|| weak.upgrade().is_none());
    expect_occupied();
    drop(weak);
    until(slot_available);

    let after = heap_activity();
    assert_eq!(
        before, after,
        "static task lifecycle touched TLSF heap (attempts, frees)"
    );
    println!(
        "P4_STATIC_POOL_OK slots=1 bytes={CAPACITY_BYTES} stack=5120 align=16 from=0 to=1 reuse=1 \
         pending_wake=1 held_refs=1 heap_alloc=0 heap_free=0 heap_remaining={}",
        ax_alloc::global_allocator().available_bytes(),
    );
}
