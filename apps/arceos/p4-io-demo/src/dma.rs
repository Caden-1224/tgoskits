//! Acceptance probe for SRAM GDMA; this is not part of the DMA driver.

use core::sync::atomic::{AtomicUsize, Ordering};

use ax_runtime::{
    p4_gdma::{self, DESCRIPTOR_LIMIT, GUARD, ResultKind},
    task::{
        sched::{CpuId, CpuSet},
        thread::current::{current_thread_handle, set_current_thread_affinity},
    },
};
use ax_std::{println, time::Duration};

const IDLE: usize = 0;
const PASS: usize = 1;
const FAIL: usize = 2;
const RUNNING: usize = 3;
static STATE: AtomicUsize = AtomicUsize::new(IDLE);

pub(super) fn init() {
    // In the default image IRQ on hart 1 wakes a pinned hart-0 submitter.
    if let Err(error) = p4_gdma::init(ax_runtime::hal::cpu_num() - 1) {
        STATE.store(FAIL, Ordering::Release);
        println!("P4_DMA_INIT result=FAIL error={error:?}");
    }
}

pub(super) fn status() {
    println!(
        "P4_DMA_STATUS result={}",
        match STATE.load(Ordering::Acquire) {
            IDLE => "NOT_RUN",
            PASS => "PASS",
            _ => "FAIL",
        }
    );
}

pub(super) fn start() {
    println!("P4_DMA_TEST result=START");
    STATE.store(RUNNING, Ordering::Release);
    let all_ok = match run_on_hart_zero() {
        Ok(ok) => ok,
        Err(error) => {
            println!("P4_DMA_ERROR {error:?}");
            false
        }
    };
    STATE.store(if all_ok { PASS } else { FAIL }, Ordering::Release);
    println!(
        "P4_DMA_TEST result={}",
        if all_ok { "PASS" } else { "FAIL" }
    );
}

pub(super) fn observe() {
    // Leave the cumulative ticker's ordinary wake path free of the GDMA lock.
    if STATE.load(Ordering::Acquire) == RUNNING {
        observe_active();
    }
}

#[inline(never)]
fn observe_active() {
    p4_gdma::release_test_irq();
}

fn run_on_hart_zero() -> Result<bool, ax_runtime::task::thread::TaskError> {
    // Reuse the console task and its existing same-hart ticker rather than
    // compete for two more stacks in the cumulative image.
    let previous = current_thread_handle()?.affinity()?;
    let mut affinity = CpuSet::empty(ax_runtime::CPU_CAPACITY);
    assert!(affinity.insert(CpuId::new(0)));
    set_current_thread_affinity(affinity)?;
    let ok = run();
    set_current_thread_affinity(previous)?;
    Ok(ok)
}

fn pattern(i: usize, seed: usize) -> u8 {
    (i.wrapping_mul(109).wrapping_add(seed * 37) ^ (i >> 5)) as u8
}

#[inline(never)]
fn run() -> bool {
    let mut all_ok = true;
    for (index, (name, len, withhold)) in [
        ("short", 63, false),
        ("limit", DESCRIPTOR_LIMIT, false),
        ("chain", DESCRIPTOR_LIMIT + 38, false),
        ("timeout", 63, true),
        ("retry", 63, false),
    ]
    .into_iter()
    .enumerate()
    {
        let (mut data, mut source, mut guards) = (false, false, false);
        let result = p4_gdma::copy_test(
            len,
            Duration::from_millis(if withhold { 20 } else { 200 }),
            withhold,
            |src, dst| {
                src.fill(0xa5);
                dst.fill(0x5a);
                for i in 0..len {
                    src[GUARD + i] = pattern(i, index);
                }
            },
            |src, dst| {
                source = src[GUARD..GUARD + len]
                    .iter()
                    .enumerate()
                    .all(|(i, byte)| *byte == pattern(i, index));
                data = dst[GUARD..GUARD + len]
                    .iter()
                    .enumerate()
                    .all(|(i, byte)| *byte == pattern(i, index));
                guards = src[..GUARD]
                    .iter()
                    .chain(&src[GUARD + len..])
                    .all(|b| *b == 0xa5)
                    && dst[..GUARD]
                        .iter()
                        .chain(&dst[GUARD + len..])
                        .all(|b| *b == 0x5a);
            },
        );
        match result {
            Ok(report) => {
                let relevant_irq = report.irq.zip(report.released).is_some_and(|(irq, park)| {
                    irq.was_blocked
                        && irq.wake_park == Some(park.generation)
                        && report.submit_hart == 0
                        && park.hart == 0
                        && report.resumes_hart == 0
                        && irq.hart == ax_runtime::hal::cpu_num() - 1
                        && report.submit_ns <= park.ns
                        && park.ns <= irq.ns
                        && irq.ns <= report.resumes_ns
                });
                let outcome_ok = if withhold {
                    report.result == ResultKind::Timeout && report.irq.is_none()
                } else {
                    report.result == ResultKind::Copied && relevant_irq
                };
                let ok = source && data && guards && outcome_ok && report.notifications == 1;
                println!(
                    "P4_DMA_CASE name={name} len={len} result={} copied={data} source={source} \
                     guards={guards} {report:?}",
                    if ok { "PASS" } else { "FAIL" }
                );
                all_ok &= ok;
            }
            Err(error) => {
                println!("P4_DMA_CASE name={name} len={len} result=FAIL error={error:?}");
                all_ok = false;
            }
        }
    }
    all_ok
}
