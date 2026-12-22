//! One bounded two-hop RX sample. Only a detached Blocked activation followed
//! by the matching incoming switch tail advances either hop. No IRQ logging.
use core::sync::atomic::{
    AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

use crate::{
    runtime::task_runtime,
    thread::{ThreadId, current::current_thread_id},
};

const IDLE: u32 = 0;
const SIGNAL: u32 = 1;
const WORKER_READY: u32 = 2;
const WORKER_IN: u32 = 3;
const FANOUT: u32 = 4;
const SELECTED: u32 = 5;
const READER_READY: u32 = 6;
const COMPLETE: u32 = 7;
// Single producer per phase: fixed IRQ hart, its pinned worker, then reader.
// Release publishes each phase's payload. COMPLETE freezes the first pair.
static PHASE: AtomicU32 = AtomicU32::new(IDLE);
static EVENTS: AtomicU32 = AtomicU32::new(0);
static PENDING: AtomicU32 = AtomicU32::new(0);
static MERGED: AtomicU32 = AtomicU32::new(0);
static STICKY: AtomicU32 = AtomicU32::new(0);
static LAST: AtomicUsize = AtomicUsize::new(usize::MAX);
static EVENT: AtomicU32 = AtomicU32::new(0);
static IRQ: AtomicUsize = AtomicUsize::new(usize::MAX);
static QUEUE: AtomicUsize = AtomicUsize::new(0);
static TASK: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static PARK: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static TARGET: [AtomicUsize; 2] = [const { AtomicUsize::new(usize::MAX) }; 2];
static HART: [AtomicUsize; 2] = [const { AtomicUsize::new(usize::MAX) }; 2];
static NS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn hart() -> usize {
    let id;
    // SAFETY: the board runs in machine mode; this only reads the hart ID.
    unsafe { core::arch::asm!("csrr {}, mhartid", out(reg) id, options(nomem, nostack)) };
    id
}
fn stamp(index: usize) {
    NS[index].store(task_runtime::monotonic_now().as_nanos(), Relaxed);
}
/// Bind the sole raw worker and its permanent progress queue before waiting.
pub fn worker(id: ThreadId, queue: &crate::sync::WaitQueue) {
    QUEUE.store(core::ptr::from_ref(queue).addr(), Relaxed);
    TASK[0].store(id.as_u64(), Release);
}
/// Bind the unique reader before READY.
pub fn reader(id: ThreadId) {
    TASK[1].store(id.as_u64(), Release);
}
/// Actual hart of the latest successful RX publication.
pub fn last_hart() -> Option<usize> {
    let id = LAST.load(Relaxed);
    (id != usize::MAX).then_some(id)
}
/// Called only for successfully published bytes on the single IRQ producer.
pub fn published() {
    let id = EVENTS.fetch_add(1, Relaxed).wrapping_add(1);
    LAST.store(hart(), Relaxed);
    if PHASE.load(Acquire) == IDLE && TASK[1].load(Acquire) != 0 && TASK[0].load(Acquire) != 0 {
        EVENT.store(id, Relaxed);
        IRQ.store(hart(), Relaxed);
        stamp(0);
        PHASE.store(SIGNAL, Release);
    }
}
/// Enter the fixed doorbell notification, not the later worker fanout.
pub fn signal() {
    if PHASE.load(Acquire) == SIGNAL {
        stamp(1);
    }
}
/// No activated waiter means the notification alone cannot prove a switch.
pub fn signalled(pending: bool, merged: bool) {
    if merged {
        MERGED.fetch_add(1, Relaxed);
    } else if pending {
        PENDING.fetch_add(1, Relaxed);
    }
    if PHASE.load(Acquire) == SIGNAL {
        if !pending {
            STICKY.fetch_add(1, Relaxed);
        }
        PHASE.store(IDLE, Release);
    }
}
/// Bracket only the worker's broadcast, excluding timer and completion wakes.
pub fn fanout() {
    if PHASE.load(Acquire) == WORKER_IN {
        stamp(4);
        PHASE.store(FANOUT, Release);
    }
}
/// A broadcast with no activation is not a second hop.
pub fn finish_fanout() {
    if matches!(PHASE.load(Acquire), FANOUT | SELECTED) {
        PHASE.store(IDLE, Release);
    }
}
pub(crate) fn selected(queue: &crate::sync::WaitQueue, thread: ThreadId, generation: u64) {
    if PHASE.load(Acquire) == FANOUT
        && QUEUE.load(Relaxed) == core::ptr::from_ref(queue).addr()
        && TASK[1].load(Relaxed) == thread.as_u64()
        && current_thread_id().is_ok_and(|id| id.as_u64() == TASK[0].load(Relaxed))
    {
        PARK[1].store(generation, Relaxed);
        PHASE.store(SELECTED, Release);
    }
}
pub(crate) fn ready(thread: ThreadId, generation: u64, cpu: usize) {
    let hop = match PHASE.load(Acquire) {
        SIGNAL if task_runtime::in_hard_irq() => 0,
        SELECTED
            if !task_runtime::in_hard_irq()
                && PARK[1].load(Relaxed) == generation
                && current_thread_id().is_ok_and(|id| id.as_u64() == TASK[0].load(Relaxed)) =>
        {
            1
        }
        _ => return,
    };
    if TASK[hop].load(Relaxed) != thread.as_u64() || hart() != IRQ.load(Relaxed) {
        return;
    }
    PARK[hop].store(generation, Relaxed);
    TARGET[hop].store(cpu, Relaxed);
    stamp(2 + 3 * hop);
    PHASE.store(if hop == 0 { WORKER_READY } else { READER_READY }, Release);
}
pub(crate) fn incoming(thread: ThreadId, generation: u64) {
    let hop = match PHASE.load(Acquire) {
        WORKER_READY => 0,
        READER_READY => 1,
        _ => return,
    };
    if TASK[hop].load(Relaxed) != thread.as_u64() || PARK[hop].load(Relaxed) != generation {
        return;
    }
    HART[hop].store(hart(), Relaxed);
    stamp(3 + 3 * hop);
    PHASE.store(if hop == 0 { WORKER_IN } else { COMPLETE }, Release);
}
/// A complete sample uses SYSTIMER nanoseconds in publication, signal,
/// enqueue, switch tail, broadcast, enqueue, switch tail order.
#[derive(Debug)]
pub struct Sample {
    pub event: u32,
    pub irq: usize,
    pub task: [u64; 2],
    pub park: [u64; 2],
    pub target: [usize; 2],
    pub hart: [usize; 2],
    pub ns: [u64; 7],
}
/// Return only a frozen pair. The three counters are independent diagnostics.
pub fn snapshot() -> (Option<Sample>, u32, u32, u32) {
    let sample = (PHASE.load(Acquire) == COMPLETE).then(|| Sample {
        event: EVENT.load(Relaxed),
        irq: IRQ.load(Relaxed),
        task: TASK.each_ref().map(|v| v.load(Relaxed)),
        park: PARK.each_ref().map(|v| v.load(Relaxed)),
        target: TARGET.each_ref().map(|v| v.load(Relaxed)),
        hart: HART.each_ref().map(|v| v.load(Relaxed)),
        ns: NS.each_ref().map(|v| v.load(Relaxed)),
    });
    (
        sample,
        PENDING.load(Relaxed),
        MERGED.load(Relaxed),
        STICKY.load(Relaxed),
    )
}
