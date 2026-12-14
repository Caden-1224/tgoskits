//! FP register isolation at both scheduler boundaries.

use core::{arch::asm, sync::atomic::AtomicU32, time::Duration};

use ax_runtime::task::sched::{CpuId, CpuSet, RtPriority, SchedulePolicy};
use ax_std::{println, string::String, sync::Arc, thread, time::Instant};

const ROUNDS: u32 = 8;
const CALLEE_SAVED: [usize; 12] = [8, 9, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27];

core::arch::global_asm!(include_str!("rv32f_probe.S"), yield_now = sym yield_now);

unsafe extern "C" {
    fn fp_initial_saved() -> u32;
    fn fp_round(
        input: *const u32,
        output: *mut u32,
        own: *const AtomicU32,
        other: *const AtomicU32,
        round: u32,
        cooperative: usize,
    ) -> u32;
}

extern "C" fn yield_now() {
    thread::yield_now();
}

pub(super) fn run() {
    let previous = thread::get_current_policy().unwrap();
    thread::set_current_policy(thread::SchedPolicy::Fifo { priority: 32 }).unwrap();
    for cpu in 0..ax_runtime::CPU_CAPACITY {
        let mut affinity = CpuSet::empty(ax_runtime::CPU_CAPACITY);
        assert!(affinity.insert(CpuId::new(cpu as u32)));
        for mode in ["yield", "timer"] {
            let cooperative = mode == "yield";
            let progress = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
            let priority = RtPriority::new(10).unwrap();
            let policy = if cooperative {
                SchedulePolicy::fifo(priority)
            } else {
                SchedulePolicy::round_robin_with_quantum(priority, 2_000_000).unwrap()
            };
            let started = Instant::now();
            let handles = [0, 1].map(|peer| {
                let progress = Arc::clone(&progress);
                ax_runtime::thread::builder(String::from("rv32f-peer"))
                    .stack_size(super::TASK_STACK_SIZE)
                    .affinity(affinity.clone())
                    .policy(policy)
                    .spawn(move || run_peer(cpu, peer, mode, cooperative, &progress))
                    .unwrap()
            });
            for handle in handles {
                assert_eq!(handle.join().unwrap(), 0);
            }
            demo_trace!(
                "RV32F_PHASE cpu={cpu} mode={mode} elapsed_ns={}",
                started.elapsed().as_nanos()
            );
            // On P4, let the deferred reaper run before allocating the next
            // pair of stacks: join may return before a peer is off-CPU.
            if cfg!(feature = "p4-cumulative") {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    thread::set_current_policy(previous).unwrap();
    println!("RV32F_CONTEXT_OK task_extra_bytes=52 trap_extra_bytes=144");
}

fn run_peer(cpu: usize, peer: usize, mode: &str, cooperative: bool, progress: &[AtomicU32; 2]) {
    let (hart, initial_fcsr, mstatus): (usize, usize, usize);
    // SAFETY: the probe runs in M-mode on the F-enabled target; reading these CSRs has no side effects.
    unsafe {
        asm!("csrr {hart}, mhartid", "frcsr {fcsr}", "csrr {status}, mstatus",
            hart = out(reg) hart, fcsr = out(reg) initial_fcsr, status = out(reg) mstatus,
            options(nomem, nostack));
    }
    assert_eq!(hart, cpu);
    assert_ne!(mstatus & (3 << 13), 0, "new task has FS=Off");
    assert_eq!(initial_fcsr, 0, "new task inherited another task's fcsr");
    // SAFETY: FS is enabled. The assembly routine only samples fs0..fs11.
    assert_eq!(
        unsafe { fp_initial_saved() },
        0,
        "nonzero initial FP context"
    );

    let mut expected = core::array::from_fn::<_, 33, _>(|i| {
        0x3f80_0000 + (peer as u32) * 0x0080_0000 + (i as u32)
    });
    expected[32] = [0x21, 0x43][peer];
    let mut waited = 0;
    for round in 1..=ROUNDS {
        let mut observed = [0; 33];
        // SAFETY: both images are 33 words; the shared atomics outlive the
        // call. The assembly function preserves the C ABI.
        waited += unsafe {
            fp_round(
                expected.as_ptr(),
                observed.as_mut_ptr(),
                &progress[peer],
                &progress[1 - peer],
                round,
                usize::from(cooperative),
            )
        };
        if cooperative {
            for reg in CALLEE_SAVED {
                assert_eq!(
                    observed[reg], expected[reg],
                    "peer={peer} fs reg={reg} round={round}"
                );
            }
        } else {
            assert_eq!(
                &observed[..32],
                &expected[..32],
                "peer={peer} round={round} trap register image"
            );
        }
        assert_eq!(observed[32], expected[32], "peer={peer} round={round} fcsr");
    }
    assert!(waited > 0, "peer {peer} never waited for peer progress");
    // SAFETY: the current M-mode hart is readable, also after rescheduling.
    let resumed_hart: usize;
    unsafe { asm!("csrr {}, mhartid", out(reg) resumed_hart, options(nomem, nostack)) };
    assert_eq!(resumed_hart, cpu);
    demo_trace!(
        "RV32F_PEER cpu={cpu} mode={mode} peer={peer} rounds={ROUNDS} waited={waited} fcsr={:#x}",
        expected[32]
    );
}
