//! Board-only SMP acceptance. Keep the previous stages as separate regressions.

use core::{
    hint::spin_loop,
    sync::atomic::{
        AtomicBool, AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
    time::Duration,
};

use ax_runtime::{
    hal::{irq, percpu::this_cpu_id, time},
    task::{
        sched::{CpuId, CpuSet, RtPriority, SchedulePolicy, active_cpu_set},
        sync::WaitQueue,
        thread::ThreadBuilder,
    },
};
use ax_std::{string::String, sync::Arc};

const ROUNDS: usize = 32;
const OPS: u64 = 10_000;
const INITIAL: u64 = u32::MAX as u64 - 5_000;

fn pinned(name: &str, cpu: usize, priority: u8) -> ThreadBuilder {
    let mut mask = CpuSet::empty(2);
    assert!(mask.insert(CpuId::new(cpu as u32)));
    ax_runtime::thread::builder(String::from(name))
        .stack_size(8 * 1024)
        .affinity(mask)
        .policy(SchedulePolicy::Fifo {
            priority: RtPriority::new(priority).unwrap(),
        })
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let start = time::monotonic_time();
    while !condition() {
        assert!(
            time::monotonic_time() - start < Duration::from_secs(2),
            "SMP probe timed out"
        );
        spin_loop();
    }
}

fn stack_pointer() -> usize {
    let sp;
    // SAFETY: read only the current stack pointer.
    unsafe { core::arch::asm!("mv {}, sp", out(reg) sp, options(nomem, nostack)) };
    sp
}

unsafe fn irq_sample(arg: *mut ()) {
    // SAFETY: call_on_cpu pins the caller's exclusive sample until completion.
    let sample = unsafe { &mut *arg.cast::<(usize, usize, u32)>() };
    let cpu = this_cpu_id();
    *sample = (cpu, stack_pointer(), axplat_esp32p4::msip_ack_count(cpu));
}

fn round_trips(from: usize) -> usize {
    assert_eq!(this_cpu_id(), from);
    let target = 1 - from;
    let mut ack = axplat_esp32p4::msip_ack_count(target);
    let mut remote_stack = 0;
    for _ in 0..ROUNDS {
        let mut sample = (usize::MAX, 0, 0);
        // SAFETY: sample lives until the synchronous call completes. The
        // operation reads CPU-local state, writes the sample and returns.
        unsafe { ax_ipi::call_on_cpu(irq::CpuId(target), irq_sample, (&raw mut sample).cast()) }
            .expect("remote IPI");
        let (cpu, sp, received) = sample;
        assert_eq!(cpu, target);
        assert_ne!(sp, stack_pointer());
        assert!(
            received > ack,
            "hard call did not observe a new MSIP acknowledgement"
        );
        ack = received;
        remote_stack = sp;
    }
    boot_detail!(
        "P4_SMP_IPI from={from} to={target} rounds={ROUNDS} last_ack={ack} \
         irq_sp={remote_stack:#x}"
    );
    remote_stack
}

#[derive(Default)]
struct Wake {
    queue: WaitQueue,
    busy: AtomicBool,
    released: AtomicBool,
    preempted: AtomicBool,
}

fn remote_preemption(from: usize) {
    assert_eq!(this_cpu_id(), from);
    let target = 1 - from;
    let shared = Arc::new(Wake::default());
    let high_state = Arc::clone(&shared);
    let high = pinned("smp-high", target, 24)
        .spawn(move || {
            assert_eq!(this_cpu_id(), target);
            high_state
                .queue
                .wait_until(|| high_state.released.load(Acquire));
            assert_eq!(this_cpu_id(), target);
            assert!(high_state.busy.load(Acquire));
            high_state.preempted.store(true, Release);
        })
        .expect("spawn remote high");
    let low_state = Arc::clone(&shared);
    let low = pinned("smp-low", target, 16)
        .spawn(move || {
            assert_eq!(this_cpu_id(), target);
            // Remain on-CPU in a FIFO task, with no timer IRQ to rescue a lost IPI.
            irq::set_enable(time::irq_num(), false).unwrap();
            low_state.busy.store(true, Release);
            wait_until(|| low_state.preempted.load(Acquire));
            irq::set_enable(time::irq_num(), true).unwrap();
            assert_eq!(this_cpu_id(), target);
        })
        .expect("spawn remote low");
    wait_until(|| shared.busy.load(Acquire));
    let before = axplat_esp32p4::msip_ack_count(target);
    shared.released.store(true, Release);
    assert!(shared.queue.notify_one(), "high task was not parked");
    high.join().unwrap();
    low.join().unwrap();
    let acks = axplat_esp32p4::msip_ack_count(target) - before;
    assert!(acks > 0);
    boot_detail!(
        "P4_SMP_FIFO from={from} to={target} msip_acks={acks} order=low_busy,high,low_resume \
         timer_irq=masked"
    );
}

pub fn run() {
    assert_eq!(this_cpu_id(), 0);
    let online = active_cpu_set().unwrap();
    assert_eq!(online.topology_len(), 2);
    assert!(online.contains(CpuId::new(0)) && online.contains(CpuId::new(1)));
    boot_detail!(
        "P4_SMP_START online=0,1 heap_free={}",
        ax_alloc::global_allocator().available_bytes()
    );
    ax_std::thread::sleep(Duration::from_millis(200));
    boot_detail!("P4_FIRST_SMP_SLEEP_OK");
    let irq_stack_1 = round_trips(0);
    let irq_stack_0 = Arc::new(AtomicUsize::new(0));
    let remote_stack = Arc::clone(&irq_stack_0);
    let counter = Arc::new(AtomicU64::new(INITIAL));
    let other = Arc::clone(&counter);
    let start = Arc::new(AtomicBool::new(false));
    let peer_start = Arc::clone(&start);
    let retire = Arc::new(AtomicBool::new(false));
    let peer_retire = Arc::clone(&retire);
    let peer = pinned("smp-ipi-atomic", 1, 24)
        .spawn(move || {
            remote_stack.store(round_trips(1), Release);
            wait_until(|| peer_start.load(Acquire));
            for _ in 0..OPS {
                other.fetch_add(1, SeqCst);
            }
            while !peer_retire.load(Acquire) {
                spin_loop();
            }
        })
        .expect("spawn remote IPI and atomic peer");
    // CPU0 stays runnable with IRQs enabled until the calls complete.
    wait_until(|| irq_stack_0.load(Acquire) != 0);
    assert_ne!(irq_stack_0.load(Relaxed), irq_stack_1);
    start.store(true, Release);
    for _ in 0..OPS {
        counter.fetch_add(1, SeqCst);
    }
    wait_until(|| counter.load(SeqCst) == INITIAL + 2 * OPS);
    let final_count = counter.load(SeqCst);
    assert_eq!(final_count, INITIAL + 2 * OPS);
    boot_detail!(
        "P4_SMP_ATOMIC ops={} initial={INITIAL} final={final_count}",
        2 * OPS
    );
    ax_std::thread::sleep(Duration::from_millis(200));
    boot_detail!("P4_SMP_PROBE_TIMER_WHILE_PEER_ALIVE_OK");
    retire.store(true, Release);
    peer.join().unwrap();
    boot_detail!("P4_SMP_PROBE_PEER_JOIN_OK");
    ax_std::thread::sleep(Duration::from_millis(200));
    remote_preemption(0);
    ax_std::thread::sleep(Duration::from_millis(200));
    let peer = pinned("smp-wake", 1, 24)
        .spawn(|| remote_preemption(1))
        .expect("spawn remote wake producer");
    peer.join().unwrap();
    boot_detail!("P4_SMP_OK");
}
