//! Same-CPU ArceOS measurements. UART output stays outside timed intervals.

use core::{arch::asm, cmp::Reverse, hint::black_box};

#[cfg(feature = "fixed-sched-probe")]
mod fixed_sched_probe;
#[cfg(feature = "wake-latency-probe")]
mod wake_latency;

use ax_std::{
    collections::BinaryHeap,
    os::arceos::{
        api::time::ax_monotonic_time,
        modules::ax_runtime::{
            self,
            task::{
                sched::{CpuId, CpuSet, RtPriority, SchedulePolicy},
                thread::{ThreadHandle, current::set_current_thread_affinity},
            },
        },
    },
    println,
    sync::{
        Arc, Mutex, Queue,
        atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
    },
    thread::{self, SchedPolicy},
    time::Duration,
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
    // SAFETY: This probe runs on RV32 machine-mode platforms.
    unsafe { asm!("csrr {value}, mcycle", value = out(reg) value, options(nostack)) };
    value
}

fn now_ns() -> u64 {
    ax_monotonic_time().as_nanos() as u64
}

fn cpu0_affinity() -> CpuSet {
    let mut affinity = CpuSet::empty(ax_runtime::CPU_CAPACITY);
    assert!(affinity.insert(CpuId::new(0)));
    affinity
}

fn spawn_fifo(priority: u8, entry: impl FnOnce() + Send + 'static) -> ThreadHandle {
    ax_runtime::thread::builder(Default::default())
        .stack_size(STACK_SIZE)
        .affinity(cpu0_affinity())
        .policy(SchedulePolicy::fifo(RtPriority::new(priority).unwrap()))
        .spawn(entry)
        .expect("spawn pinned benchmark peer")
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

// Nearest-rank p99 is the smallest of the largest 101 of 10,000 samples.
// Reserve the entire tail before the peer starts, independent of cycle counts.
const HANDOFF_COUNT: usize = HANDOFF_PAIRS * 2;
const TAIL_LEN: usize = HANDOFF_COUNT - (HANDOFF_COUNT * 99).div_ceil(100) + 1;

struct HandoffSamples {
    tail: BinaryHeap<Reverse<u32>>,
    count: usize,
    sum: u64,
    min: u32,
    max: u32,
}

impl HandoffSamples {
    fn new() -> Self {
        Self {
            tail: BinaryHeap::with_capacity(TAIL_LEN),
            count: 0,
            sum: 0,
            min: u32::MAX,
            max: 0,
        }
    }

    fn push(&mut self, value: u32) {
        self.count += 1;
        self.sum += u64::from(value);
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        if self.tail.len() < TAIL_LEN {
            self.tail.push(Reverse(value));
        } else if let Some(mut smallest) = self.tail.peek_mut()
            && value > smallest.0
        {
            *smallest = Reverse(value);
        }
    }

    fn report(&self) {
        let n = self.count;
        assert_eq!(n, HANDOFF_COUNT);
        let min = self.min;
        let max = self.max;
        let p99 = self.tail.peek().expect("complete handoff sample set").0;
        let mean = self.sum / n as u64;
        assert!(max > 0, "measurement clock must advance");
        println!(
            "PERF metric=fifo_yield_handoff unit=mcycle n={n} min={min} mean={mean} p99={p99} \
             max={max}"
        );
    }
}

fn measure_fifo_yield_handoff() {
    // One word for the outgoing cycle stamp, one counter to reject a no-op yield.
    let state = Arc::new((AtomicU32::new(0), AtomicUsize::new(0)));
    let peer_state = state.clone();
    let samples = Arc::new(Mutex::new(HandoffSamples::new()));
    let peer_samples = samples.clone();
    let peer = spawn_fifo(10, move || {
        for pair in 0..HANDOFF_PAIRS + WARMUP_PAIRS {
            let elapsed = cycle().wrapping_sub(peer_state.0.load(Relaxed));
            if pair >= WARMUP_PAIRS {
                peer_samples.lock().push(elapsed);
            }
            peer_state.1.store(pair + 1, Relaxed);
            peer_state.0.store(cycle(), Relaxed);
            thread::yield_now();
        }
    });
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
    samples.lock().report();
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
    let producer = spawn_fifo(11, move || {
        let first = now_ns();
        outgoing.send(first, None).unwrap();
        for _ in 1..QUEUE_MESSAGES {
            outgoing.send(now_ns(), None).unwrap();
        }
    });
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

fn changed_blocks(a: &[u8; FRAME_PIXELS], b: &[u8; FRAME_PIXELS]) -> usize {
    const BLOCK: usize = 5;
    const AREA: u16 = (BLOCK * BLOCK) as u16;
    const MEAN_DELTA_THRESHOLD: u16 = 32;
    let mut count = 0;
    for (a_rows, b_rows) in a
        .as_chunks::<{ FRAME_WIDTH * BLOCK }>()
        .0
        .iter()
        .zip(b.as_chunks::<{ FRAME_WIDTH * BLOCK }>().0)
    {
        for x in (0..FRAME_WIDTH).step_by(BLOCK) {
            let mut sum_a = 0;
            let mut sum_b = 0;
            for y in 0..BLOCK {
                let start = y * FRAME_WIDTH + x;
                for i in start..start + BLOCK {
                    sum_a += u16::from(a_rows[i]);
                    sum_b += u16::from(b_rows[i]);
                }
            }
            count += usize::from(sum_a.abs_diff(sum_b) >= MEAN_DELTA_THRESHOLD * AREA);
        }
    }
    count
}

fn frame_diff() {
    assert_eq!(
        changed_blocks(black_box(&BASELINE), black_box(&BASELINE)),
        0
    );
    let mut samples = [0; FRAME_SAMPLES];
    for sample in &mut samples {
        let start = cycle();
        let changed_blocks = black_box(changed_blocks(black_box(&BASELINE), black_box(&CHANGED)));
        let elapsed = cycle().wrapping_sub(start);
        // Six columns cross the threshold in each of five rows of blocks.
        assert_eq!(changed_blocks, 30);
        *sample = elapsed;
    }
    report_sorted("frame_diff_160x120", "mcycle", &mut samples);
}

/// Run the configured standalone benchmark.
pub fn run() {
    set_current_thread_affinity(cpu0_affinity()).expect("pin benchmarks to CPU0");
    // SAFETY: This standalone M-mode benchmark requires an advancing mcycle counter.
    unsafe { asm!("csrci mcountinhibit, 1", options(nostack)) };
    #[cfg(feature = "fixed-sched-probe")]
    if fixed_sched_probe::run() < 11 {
        println!("RTOS_PERF_SKIPPED: benchmark needs FIFO priority 11");
        return;
    }
    if cfg!(feature = "p4-cumulative") {
        assert_eq!(option_env!("AX_TASK_RT_PRIORITY_LEVELS"), Some("32"));
    }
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
    if !cfg!(feature = "wake-latency-probe") || cfg!(feature = "p4-cumulative") {
        measure_fifo_yield_handoff();
        deadline_wake();
        queue();
        frame_diff();
    }
    if cfg!(feature = "p4-cumulative") {
        println!("RTOS_PERF_OK env={environment}");
        thread::sleep(Duration::from_millis(200));
    }
    #[cfg(feature = "wake-latency-probe")]
    wake_latency::run();
    if cfg!(feature = "p4-cumulative") {
        println!("P4_WAKE_PROFILE_OK");
    } else {
        println!("RTOS_PERF_OK env={environment}");
    }
}
