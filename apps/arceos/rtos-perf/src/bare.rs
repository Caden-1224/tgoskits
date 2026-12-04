//! Single-core ArceOS measurements. UART output stays outside timed intervals.

use core::{arch::asm, hint::black_box};

use ax_std::{
    os::arceos::api::time::ax_monotonic_time,
    println,
    sync::{
        Arc, Mutex, Queue,
        atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
    },
    thread::{self, SchedPolicy},
    time::Duration,
    vec::Vec,
};

const STACK_SIZE: usize = 8 * 1024;
const HANDOFF_PAIRS: usize = 5_000;
const WARMUP_PAIRS: usize = 16;
const WAKE_SAMPLES: usize = 256;
const QUEUE_MESSAGES: u32 = 4_096;
const FRAME_WIDTH: usize = 160;
const FRAME_PIXELS: usize = FRAME_WIDTH * 120;
const FRAME_SAMPLES: usize = 256;

// Read-only fixtures stay in flash on P4, not in the small kernel heap.
static BASELINE: [u8; FRAME_PIXELS] = [32; FRAME_PIXELS];
static CHANGED: [u8; FRAME_PIXELS] = {
    let mut pixels = BASELINE;
    let mut y = 40;
    while y < 64 {
        let mut x = 48;
        while x < 80 {
            pixels[y * FRAME_WIDTH + x] = 96;
            x += 1;
        }
        y += 1;
    }
    pixels
};

// P4 reports core cycles; QEMU TCG exposes an emulated mcycle, not real CPU cycles.
fn cycle() -> u32 {
    let value;
    // SAFETY: This app is built only for the single-core RV32 machine-mode platforms.
    unsafe { asm!("csrr {value}, mcycle", value = out(reg) value, options(nostack)) };
    value
}

fn now_ns() -> u64 {
    ax_monotonic_time().as_nanos() as u64
}

fn fifo(priority: u8) -> thread::Builder {
    thread::Builder::new()
        .stack_size(STACK_SIZE)
        .policy(SchedPolicy::Fifo { priority })
}

fn report_sorted(name: &str, unit: &str, samples: &mut [u32]) {
    samples.sort_unstable();
    let n = samples.len();
    let min = samples[0];
    let max = samples[n - 1];
    let p99 = samples[(n * 99).div_ceil(100) - 1];
    let mean = samples.iter().map(|&v| u64::from(v)).sum::<u64>() / n as u64;
    assert!(max > 0, "measurement clock must advance");
    println!("PERF metric={name} unit={unit} n={n} min={min} mean={mean} p99={p99} max={max}");
}

fn context_switch() {
    // One word for the outgoing cycle stamp, one counter to reject a no-op yield.
    let state = Arc::new((AtomicU32::new(0), AtomicUsize::new(0)));
    let peer_state = state.clone();
    let samples = Arc::new(Mutex::new(Vec::with_capacity(HANDOFF_PAIRS * 2)));
    let peer_samples = samples.clone();
    let peer = fifo(10)
        .spawn(move || {
            for pair in 0..HANDOFF_PAIRS + WARMUP_PAIRS {
                let elapsed = cycle().wrapping_sub(peer_state.0.load(Relaxed));
                if pair >= WARMUP_PAIRS {
                    peer_samples.lock().push(elapsed);
                }
                peer_state.1.store(pair + 1, Relaxed);
                peer_state.0.store(cycle(), Relaxed);
                thread::yield_now();
            }
        })
        .unwrap();
    for pair in 0..HANDOFF_PAIRS + WARMUP_PAIRS {
        state.0.store(cycle(), Relaxed);
        thread::yield_now();
        let elapsed = cycle().wrapping_sub(state.0.load(Relaxed));
        assert_eq!(state.1.load(Relaxed), pair + 1, "yield must reach the peer");
        if pair >= WARMUP_PAIRS {
            samples.lock().push(elapsed);
        }
    }
    peer.join().unwrap();
    let mut samples = samples.lock();
    assert_eq!(samples.len(), HANDOFF_PAIRS * 2);
    report_sorted("fifo_yield_handoff", "mcycle", &mut samples);
}

fn deadline_wake() {
    let mut samples = [0; WAKE_SAMPLES];
    for sample in &mut samples {
        let deadline = ax_monotonic_time() + Duration::from_millis(4);
        thread::sleep_until(deadline);
        *sample = (ax_monotonic_time() - deadline)
            .as_nanos()
            .try_into()
            .unwrap();
    }
    report_sorted("deadline_to_resume", "ns", &mut samples);
}

fn queue() {
    // The timestamp is the 8-byte SPSC payload; sequence is implicit on this FIFO.
    let queue = Arc::new(Queue::<u64, 8>::new());
    let outgoing = queue.clone();
    let producer = fifo(11)
        .spawn(move || {
            let first = now_ns();
            outgoing.send(first, None).unwrap();
            for _ in 1..QUEUE_MESSAGES {
                outgoing.send(now_ns(), None).unwrap();
            }
        })
        .unwrap();
    let mut sum = 0;
    let mut first = 0;
    let mut last = 0;
    for i in 0..QUEUE_MESSAGES {
        let sent = queue.recv(None).unwrap();
        last = now_ns();
        if i == 0 {
            first = sent;
        }
        sum += last - sent;
    }
    producer.join().unwrap();
    let elapsed = last - first;
    let per_sec = u64::from(QUEUE_MESSAGES) * 1_000_000_000 / elapsed;
    let mean = sum / u64::from(QUEUE_MESSAGES);
    assert!(per_sec > 0 && mean > 0);
    println!(
        "PERF metric=queue_spsc n={QUEUE_MESSAGES} capacity=8 bytes=8 elapsed_ns={elapsed} \
         msg_per_s={per_sec} mean_ns={mean}"
    );
}

fn frame_diff() {
    let mut samples = [0; FRAME_SAMPLES];
    for sample in &mut samples {
        let start = cycle();
        let sad: u32 = black_box(&BASELINE[..])
            .iter()
            .zip(black_box(&CHANGED[..]))
            .map(|(&a, &b)| u32::from(a.abs_diff(b)))
            .sum();
        let sad = black_box(sad);
        let elapsed = cycle().wrapping_sub(start);
        assert_eq!(sad, 49_152);
        *sample = elapsed;
    }
    report_sorted("frame_diff_160x120", "mcycle", &mut samples);
}

#[unsafe(no_mangle)]
fn main() {
    // SAFETY: This standalone M-mode benchmark requires an advancing mcycle counter.
    unsafe { asm!("csrci mcountinhibit, 1", options(nostack)) };
    thread::set_current_policy(SchedPolicy::Fifo { priority: 10 }).unwrap();
    let environment = if cfg!(feature = "esp32p4") {
        "p4"
    } else {
        "qemu-rv32"
    };
    println!("RTOS_PERF_START env={environment}");
    if cfg!(feature = "esp32p4") {
        let start = cycle();
        let start_ns = now_ns();
        let elapsed = loop {
            let elapsed = now_ns() - start_ns;
            if elapsed >= 100_000_000 {
                break elapsed;
            }
        };
        let hz = u64::from(cycle().wrapping_sub(start)) * 1_000_000_000 / elapsed;
        assert!(hz > 0);
        println!("PERF_CLOCK source=systimer cpu_hz={hz}");
    }
    context_switch();
    deadline_wake();
    queue();
    frame_diff();
    println!("RTOS_PERF_OK env={environment}");
}
