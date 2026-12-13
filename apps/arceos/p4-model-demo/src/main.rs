//! Fixed-input INT8 checks, then an interactive UART intent probe.

#![no_std]
#![no_main]

#[cfg(feature = "esp32p4")]
mod line;
#[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
mod primitives;
#[cfg(feature = "p4-freertos")]
use freertos_shim as _;

#[cfg(all(target_arch = "riscv32", feature = "smp"))]
mod smp_probe;
#[cfg(all(target_arch = "riscv32", feature = "smp"))]
mod static_pool_probe;
#[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
mod timer_probe;
#[cfg(all(target_arch = "riscv32", feature = "p4-freertos"))]
mod freertos_probe;
#[cfg(feature = "esp32p4")]
mod uart;

use core::{cell::UnsafeCell, hint::spin_loop};

use ax_std::{
    os::arceos::api::time::ax_monotonic_time,
    println,
    string::String,
    sync::{
        Arc, PriorityWaitQueue,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, SchedPolicy},
    time::{Duration, Instant},
};

const FEATURES: usize = 1024;
const CLASSES: usize = 3;
const MAX_N: usize = 3;
const MAX_CHARS: usize = 128;
const MAX_CLASS_CODE: u8 = 3;

const MODEL_LIMIT_BYTES: usize = 16 * 1024;
const WORK_BUFFER_LIMIT_BYTES: usize = 4 * 1024;

const MODEL_PRIORITY: u8 = 1;
const TICKER_PRIORITY: u8 = 10;
const MAIN_PRIORITY: u8 = if cfg!(feature = "p4-cumulative") {
    32
} else {
    99
};
const WORKER_STACK_SIZE: usize = 8 * 1024;
// The model-stage ticker keeps the #46 8 KiB budget. The post-model UART
// ticker only samples a deadline and can use 6 KiB when FreeRTOS leaves two
// C tasks resident; its stack lower bound is not reported on hardware.
const TICKER_STACK_SIZE: usize = 8 * 1024;
#[allow(dead_code)]
const UART_TICKER_STACK_SIZE: usize = if cfg!(feature = "p4-freertos") {
    6 * 1024
} else {
    TICKER_STACK_SIZE
};

/// Predefined periodic wake interval and acceptance threshold (ticket 30).
const TICK_PERIOD_MS: u64 = 10;
const WAKE_SAMPLES: usize = 100;
const WAKE_WARMUP: usize = 5;
const MAX_WAKE_LATENCY_US: u64 = 15_000;
const TIMED_RUNS: usize = 100;
const WARMUP_RUNS: usize = 8;

const PARITY_SAMPLE: &str = "推理的时候高优先级任务插进来过吗";
const TIMING_SAMPLE: &str = "最晚迟了多久才醒";

/// Symbols with stable names so the map/nm can prove the payload is in Flash
/// `.rodata` rather than copied into L2MEM.
const MODEL_LEN: usize = include_bytes!("../model/intent_model.bin").len();
const GOLDEN_LEN: usize = include_bytes!("../model/board_vectors.bin").len();
const _: () = assert!(MODEL_LEN <= MODEL_LIMIT_BYTES);
const _: () = assert!(GOLDEN_LEN <= 64 * 1024);
#[unsafe(no_mangle)]
pub static MODEL_PAYLOAD: [u8; MODEL_LEN] = *include_bytes!("../model/intent_model.bin");
#[unsafe(no_mangle)]
pub static BOARD_VECTORS: [u8; GOLDEN_LEN] = *include_bytes!("../model/board_vectors.bin");

struct Model {
    features: usize,
    classes: usize,
    max_n: usize,
    unknown_margin: i32,
    biases: [i32; CLASSES],
    weights: &'static [u8],
}

struct WorkBuffer {
    chars: [char; MAX_CHARS],
    features: [u8; FEATURES / 8],
    ngram: [u8; MAX_N * 4 + 1],
    scores: [i32; CLASSES],
}

impl WorkBuffer {
    const fn new() -> Self {
        Self {
            chars: ['\0'; MAX_CHARS],
            features: [0; FEATURES / 8],
            ngram: [0; MAX_N * 4 + 1],
            scores: [0; CLASSES],
        }
    }
}

/// The single work buffer.  It is static so the hot path performs no allocation
/// and the bound is visible in the map.  Access is serialized by program order:
/// main borrows it for the parity pass, the borrow ends before the worker is
/// spawned, and the worker is then the only borrower.  No third borrower exists.
struct WorkCell(UnsafeCell<WorkBuffer>);

// SAFETY: this platform has one scheduler and the two borrows never overlap;
// main's borrow is scoped to `check_golden` before `spawn`.
unsafe impl Sync for WorkCell {}

impl WorkCell {
    fn as_mut_ptr(&self) -> *mut WorkBuffer {
        self.0.get()
    }
}

static WORK: WorkCell = WorkCell(UnsafeCell::new(WorkBuffer::new()));

fn read_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn read_i32(data: &[u8], offset: usize) -> i32 {
    read_u32(data, offset) as i32
}

impl Model {
    fn parse(data: &'static [u8]) -> Result<Self, &'static str> {
        if data.len() < 18 || &data[0..4] != b"ITM1" {
            return Err("model magic");
        }
        let version = read_u16(data, 4);
        let features = read_u16(data, 6) as usize;
        let classes = data[8] as usize;
        let max_n = data[9] as usize;
        let unknown_margin = read_i32(data, 14);
        if version != 1 {
            return Err("model version");
        }
        if features != FEATURES || classes != CLASSES || max_n != MAX_N {
            return Err("model shape");
        }
        if unknown_margin < 0 {
            return Err("unknown margin");
        }
        let biases_offset = 18;
        let weights_offset = biases_offset + 4 * classes;
        let expected_len = weights_offset + classes * features;
        if data.len() != expected_len {
            return Err("model length");
        }
        let mut biases = [0; CLASSES];
        for (index, bias) in biases.iter_mut().enumerate() {
            *bias = read_i32(data, biases_offset + 4 * index);
        }
        Ok(Self {
            features,
            classes,
            max_n,
            unknown_margin,
            biases,
            weights: &data[weights_offset..],
        })
    }
}

fn is_punctuation(c: char) -> bool {
    if c.is_ascii() {
        matches!(c, '!'..='/' | ':'..='@' | '['..='`' | '{'..='~')
    } else {
        matches!(
            c,
            '·' | '—'
                | '‘'
                | '’'
                | '“'
                | '”'
                | '…'
                | '、'
                | '。'
                | '《'
                | '》'
                | '【'
                | '】'
                | '！'
                | '（'
                | '）'
                | '，'
                | '：'
                | '；'
                | '？'
        )
    }
}

fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{0085}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
    )
}

fn normalize(
    text: &str,
    buffer: &mut WorkBuffer,
    stack: Option<&Shared>,
) -> Result<usize, &'static str> {
    if let Some(shared) = stack {
        sample_stack_sp(&shared.worker_entry_sp, &shared.worker_min_sp);
    }
    let mut len = 0;
    let mut pending_space = false;
    let mut seen = false;
    for c in text.chars() {
        if is_punctuation(c) {
            continue;
        }
        if is_whitespace(c) {
            if seen {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if len >= MAX_CHARS {
                return Err("text too long");
            }
            buffer.chars[len] = ' ';
            len += 1;
            pending_space = false;
        }
        if len >= MAX_CHARS {
            return Err("text too long");
        }
        buffer.chars[len] = c.to_ascii_lowercase();
        len += 1;
        seen = true;
    }
    Ok(len)
}

fn fnv1a32(data: &[u8]) -> u32 {
    let mut hash = 2_166_136_261u32;
    for &byte in data {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

fn feature_bitmap(model: &Model, buffer: &mut WorkBuffer, len: usize, stack: Option<&Shared>) {
    if let Some(shared) = stack {
        sample_stack_sp(&shared.worker_entry_sp, &shared.worker_min_sp);
    }
    buffer.features.fill(0);
    let mut scratch = [0u8; 4];
    for n in 1..=model.max_n {
        if len < n {
            break;
        }
        for start in 0..=len - n {
            buffer.ngram[0] = n as u8;
            let mut used = 1;
            for offset in 0..n {
                let c = buffer.chars[start + offset];
                let encoded = c.encode_utf8(&mut scratch);
                let bytes = encoded.as_bytes();
                buffer.ngram[used..used + bytes.len()].copy_from_slice(bytes);
                used += bytes.len();
            }
            let index = (fnv1a32(&buffer.ngram[..used]) % model.features as u32) as usize;
            buffer.features[index / 8] |= 1 << (index % 8);
        }
    }
}

/// Returns (class code, margin, active feature count).  Class code 3 is
/// `unknown`; scores stay in `buffer.scores`.
fn infer(
    model: &Model,
    text: &str,
    buffer: &mut WorkBuffer,
    stack: Option<&Shared>,
) -> Result<(u8, i32, usize), &'static str> {
    if let Some(shared) = stack {
        sample_stack_sp(&shared.worker_entry_sp, &shared.worker_min_sp);
    }
    let len = normalize(text, buffer, stack)?;
    feature_bitmap(model, buffer, len, stack);
    buffer.scores = model.biases;
    let mut active = 0;
    for (byte_index, &byte) in buffer.features.iter().enumerate() {
        if byte == 0 {
            continue;
        }
        active += byte.count_ones() as usize;
        for bit in 0..8 {
            if byte & (1 << bit) == 0 {
                continue;
            }
            let index = byte_index * 8 + bit;
            for class in 0..model.classes {
                buffer.scores[class] +=
                    (model.weights[class * model.features + index] as i8) as i32;
            }
        }
    }

    let mut top = 0usize;
    let mut second = 0usize;
    for index in 1..model.classes {
        if buffer.scores[index] > buffer.scores[top] {
            second = top;
            top = index;
        } else if index != top && (second == top || buffer.scores[index] > buffer.scores[second]) {
            second = index;
        }
    }
    if second == top {
        second = if top == 0 { 1 } else { 0 };
    }
    let margin = buffer.scores[top] - buffer.scores[second];
    let code = if top as u8 == MAX_CLASS_CODE - 1 || margin < model.unknown_margin {
        MAX_CLASS_CODE
    } else {
        top as u8
    };
    Ok((code, margin, active))
}

fn class_name(code: u8) -> &'static str {
    match code {
        0 => "wake",
        1 => "preempt",
        2 => "other",
        _ => "unknown",
    }
}

struct Golden {
    model_fnv: u32,
    scale_bits: u32,
    unknown_margin: i32,
    count: usize,
    vectors: &'static [u8],
}

impl Golden {
    fn parse(data: &'static [u8]) -> Result<Self, &'static str> {
        if data.len() < 24 || &data[0..4] != b"BGV1" {
            return Err("golden magic");
        }
        if read_u16(data, 4) != 1 {
            return Err("golden version");
        }
        if read_u16(data, 6) as usize != FEATURES
            || data[8] as usize != MAX_N
            || data[9] as usize != CLASSES
        {
            return Err("golden shape");
        }
        let count = read_u16(data, 10) as usize;
        if count == 0 {
            return Err("golden empty");
        }
        Ok(Self {
            model_fnv: read_u32(data, 12),
            unknown_margin: read_i32(data, 16),
            scale_bits: read_u32(data, 20),
            count,
            vectors: &data[24..],
        })
    }
}

fn check_golden(model: &Model, golden: &Golden, buffer: &mut WorkBuffer) -> bool {
    let model_fnv = fnv1a32(&MODEL_PAYLOAD);
    let model_scale_bits = read_u32(&MODEL_PAYLOAD, 10);
    if golden.model_fnv != model_fnv {
        println!(
            "PARITY_HEADER_FAIL model_fnv=0x{:08x} golden_fnv=0x{:08x}",
            model_fnv, golden.model_fnv
        );
        return false;
    }
    if golden.unknown_margin != model.unknown_margin || golden.scale_bits != model_scale_bits {
        println!("PARITY_HEADER_FAIL margin_or_scale");
        return false;
    }
    let mut offset = 0;
    let mut passed = 0usize;
    let mut failed = 0usize;
    for _ in 0..golden.count {
        if offset + 2 > golden.vectors.len() {
            println!("PARITY_PARSE_FAIL truncated length");
            return false;
        }
        let text_len = read_u16(golden.vectors, offset) as usize;
        offset += 2;
        if offset + text_len + 1 + 4 * CLASSES > golden.vectors.len() {
            println!("PARITY_PARSE_FAIL truncated vector");
            return false;
        }
        let text = match core::str::from_utf8(&golden.vectors[offset..offset + text_len]) {
            Ok(text) => text,
            Err(_) => {
                println!("PARITY_PARSE_FAIL invalid utf8");
                return false;
            }
        };
        offset += text_len;
        let expected = golden.vectors[offset];
        offset += 1;
        let mut expected_scores = [0i32; CLASSES];
        for (index, score) in expected_scores.iter_mut().enumerate() {
            *score = read_i32(golden.vectors, offset + 4 * index);
        }
        offset += 4 * CLASSES;
        if expected > MAX_CLASS_CODE {
            println!("PARITY_PARSE_FAIL class code {expected}");
            return false;
        }
        let result = infer(model, text, buffer, None);
        match result {
            Ok((code, ..)) if code == expected && buffer.scores == expected_scores => {
                passed += 1;
            }
            Ok((code, margin, _)) => {
                failed += 1;
                if failed <= 8 {
                    println!(
                        "VECTOR_FAIL text=\"{text}\" want={} got={} want_scores={:?} \
                         got_scores={:?} margin={margin}",
                        class_name(expected),
                        class_name(code),
                        expected_scores,
                        buffer.scores
                    );
                }
            }
            Err(error) => {
                failed += 1;
                if failed <= 8 {
                    println!("VECTOR_FAIL text=\"{text}\" error={error}");
                }
            }
        }
    }
    if offset != golden.vectors.len() {
        println!(
            "PARITY_PARSE_FAIL trailing_bytes={}",
            golden.vectors.len() - offset
        );
        return false;
    }
    println!(
        "MODEL_PARITY vectors={} passed={passed} failed={failed}",
        golden.count
    );
    failed == 0
}

/// Bounded copy of the scheduling experiment for the ticket 31 UART command.
///
/// It is static rather than part of `Arc<Shared>` so it remains queryable after
/// the experiment tasks have exited, including from a later UART worker.
#[repr(C)]
pub struct SchedSnapshot {
    pub idle_samples: AtomicUsize,
    pub idle_max_us: AtomicU64,
    pub idle_overruns: AtomicUsize,
    pub busy_samples: AtomicUsize,
    pub busy_max_us: AtomicU64,
    pub busy_overruns: AtomicUsize,
    pub wakes_overlapping_inference: AtomicUsize,
}

impl SchedSnapshot {
    const fn new() -> Self {
        Self {
            idle_samples: AtomicUsize::new(0),
            idle_max_us: AtomicU64::new(0),
            idle_overruns: AtomicUsize::new(0),
            busy_samples: AtomicUsize::new(0),
            busy_max_us: AtomicU64::new(0),
            busy_overruns: AtomicUsize::new(0),
            wakes_overlapping_inference: AtomicUsize::new(0),
        }
    }
}

pub static SCHED_SNAPSHOT: SchedSnapshot = SchedSnapshot::new();

struct Shared {
    phase: AtomicUsize,
    ticker_ready: AtomicBool,
    timing_done: AtomicBool,
    timing_queue: PriorityWaitQueue,
    infer_running: AtomicBool,
    heap_timing_before: AtomicUsize,
    heap_timing_after: AtomicUsize,
    timing_p50_ns: AtomicU64,
    timing_p95_ns: AtomicU64,
    timing_max_ns: AtomicU64,
    timing_runs: AtomicUsize,
    max_active_features: AtomicUsize,
    idle_wakes: AtomicUsize,
    idle_samples: AtomicUsize,
    idle_max_us: AtomicU64,
    idle_overruns: AtomicUsize,
    busy_wakes: AtomicUsize,
    busy_samples: AtomicUsize,
    busy_max_us: AtomicU64,
    busy_overruns: AtomicUsize,
    preempted_during_inference: AtomicUsize,
    busy_error: AtomicBool,
    heap_busy_before: AtomicUsize,
    heap_busy_after: AtomicUsize,
    worker_entry_sp: AtomicUsize,
    worker_min_sp: AtomicUsize,
    ticker_entry_sp: AtomicUsize,
    ticker_min_sp: AtomicUsize,
}

impl Shared {
    const fn new() -> Self {
        Self {
            phase: AtomicUsize::new(0),
            ticker_ready: AtomicBool::new(false),
            timing_done: AtomicBool::new(false),
            timing_queue: PriorityWaitQueue::new(),
            infer_running: AtomicBool::new(false),
            heap_timing_before: AtomicUsize::new(0),
            heap_timing_after: AtomicUsize::new(0),
            timing_p50_ns: AtomicU64::new(0),
            timing_p95_ns: AtomicU64::new(0),
            timing_max_ns: AtomicU64::new(0),
            timing_runs: AtomicUsize::new(0),
            max_active_features: AtomicUsize::new(0),
            idle_wakes: AtomicUsize::new(0),
            idle_samples: AtomicUsize::new(0),
            idle_max_us: AtomicU64::new(0),
            idle_overruns: AtomicUsize::new(0),
            busy_wakes: AtomicUsize::new(0),
            busy_samples: AtomicUsize::new(0),
            busy_max_us: AtomicU64::new(0),
            busy_overruns: AtomicUsize::new(0),
            preempted_during_inference: AtomicUsize::new(0),
            busy_error: AtomicBool::new(false),
            heap_busy_before: AtomicUsize::new(0),
            heap_busy_after: AtomicUsize::new(0),
            worker_entry_sp: AtomicUsize::new(usize::MAX),
            worker_min_sp: AtomicUsize::new(usize::MAX),
            ticker_entry_sp: AtomicUsize::new(usize::MAX),
            ticker_min_sp: AtomicUsize::new(usize::MAX),
        }
    }
}

#[cfg(target_arch = "riscv32")]
fn read_sp() -> usize {
    let sp: usize;
    unsafe {
        core::arch::asm!("mv {}, sp", out(reg) sp);
    }
    sp
}

#[cfg(not(target_arch = "riscv32"))]
fn read_sp() -> usize {
    0
}

fn sample_stack_sp(entry: &AtomicUsize, minimum: &AtomicUsize) {
    let sp = read_sp();
    if sp == 0 {
        return;
    }
    if entry.load(Ordering::Relaxed) == usize::MAX {
        entry.store(sp, Ordering::Relaxed);
    }
    let mut current_min = minimum.load(Ordering::Relaxed);
    while sp < current_min {
        match minimum.compare_exchange_weak(current_min, sp, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => current_min = actual,
        }
    }
}

fn update_max(max: &AtomicU64, value: u64) {
    let _ = max.fetch_max(value, Ordering::Relaxed);
}

fn record_wake(shared: &Shared, phase: usize, latency_us: u64) {
    if phase == 1 {
        if shared.idle_wakes.fetch_add(1, Ordering::Relaxed) < WAKE_WARMUP {
            return;
        }
        if shared.idle_samples.load(Ordering::Relaxed) >= WAKE_SAMPLES {
            return;
        }
        shared.idle_samples.fetch_add(1, Ordering::Relaxed);
        update_max(&shared.idle_max_us, latency_us);
        if latency_us > MAX_WAKE_LATENCY_US {
            shared.idle_overruns.fetch_add(1, Ordering::Relaxed);
        }
    } else if phase == 2 {
        if shared.busy_wakes.fetch_add(1, Ordering::Relaxed) < WAKE_WARMUP {
            return;
        }
        if shared.busy_samples.load(Ordering::Relaxed) >= WAKE_SAMPLES {
            return;
        }
        shared.busy_samples.fetch_add(1, Ordering::Relaxed);
        update_max(&shared.busy_max_us, latency_us);
        if latency_us > MAX_WAKE_LATENCY_US {
            shared.busy_overruns.fetch_add(1, Ordering::Relaxed);
        }
        if shared.infer_running.load(Ordering::Acquire) {
            shared
                .preempted_during_inference
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn ticker(shared: Arc<Shared>) {
    sample_stack_sp(&shared.ticker_entry_sp, &shared.ticker_min_sp);
    shared.ticker_ready.store(true, Ordering::Release);
    let mut deadline = ax_monotonic_time();
    loop {
        deadline += Duration::from_millis(TICK_PERIOD_MS);
        thread::sleep_until(deadline);
        let resumed = ax_monotonic_time();
        let latency_us = resumed.saturating_sub(deadline).as_micros() as u64;
        sample_stack_sp(&shared.ticker_entry_sp, &shared.ticker_min_sp);
        let phase = shared.phase.load(Ordering::Acquire);
        if phase == 3 {
            break;
        }
        record_wake(&shared, phase, latency_us);
        // Do not build up a wake backlog after a long stall.
        if resumed > deadline {
            deadline = resumed;
        }
    }
}

fn sort_timings(timings: &mut [u64; TIMED_RUNS]) {
    for i in 1..TIMED_RUNS {
        let value = timings[i];
        let mut j = i;
        while j > 0 && timings[j - 1] > value {
            timings[j] = timings[j - 1];
            j -= 1;
        }
        timings[j] = value;
    }
}

fn inference_worker(shared: Arc<Shared>) {
    sample_stack_sp(&shared.worker_entry_sp, &shared.worker_min_sp);
    let model = match Model::parse(&MODEL_PAYLOAD) {
        Ok(model) => model,
        Err(error) => {
            println!("P4_MODEL_FAILED model_parse={error}");
            shared.timing_done.store(true, Ordering::Release);
            shared.timing_queue.notify_one();
            return;
        }
    };
    // SAFETY: main no longer touches WORK after the parity block above.
    let buffer = unsafe { &mut *WORK.as_mut_ptr() };

    for _ in 0..WARMUP_RUNS {
        let _ = infer(&model, TIMING_SAMPLE, buffer, None);
    }
    let heap_before = ax_alloc::global_allocator().available_bytes();
    let mut timings = [0u64; TIMED_RUNS];
    for timing in &mut timings {
        let started = Instant::now();
        if let Err(error) = infer(&model, TIMING_SAMPLE, buffer, None) {
            println!("P4_MODEL_FAILED timing_infer={error}");
            shared.timing_done.store(true, Ordering::Release);
            shared.timing_queue.notify_one();
            return;
        }
        *timing = started.elapsed().as_nanos() as u64;
    }
    let heap_after = ax_alloc::global_allocator().available_bytes();
    sort_timings(&mut timings);
    shared.timing_p50_ns.store(
        (timings[TIMED_RUNS / 2 - 1] + timings[TIMED_RUNS / 2]) / 2,
        Ordering::Relaxed,
    );
    shared
        .timing_p95_ns
        .store(timings[TIMED_RUNS * 95 / 100 - 1], Ordering::Relaxed);
    shared
        .timing_max_ns
        .store(timings[TIMED_RUNS - 1], Ordering::Relaxed);
    shared.timing_runs.store(TIMED_RUNS, Ordering::Release);
    shared
        .heap_timing_before
        .store(heap_before, Ordering::Relaxed);
    shared
        .heap_timing_after
        .store(heap_after, Ordering::Relaxed);
    shared.timing_done.store(true, Ordering::Release);
    shared.timing_queue.notify_one();

    let ready_start = Instant::now();
    while !shared.ticker_ready.load(Ordering::Acquire) {
        if Instant::now().duration_since(ready_start) >= Duration::from_secs(5) {
            println!("P4_MODEL_FAILED timeout=ticker_ready");
            shared.phase.store(3, Ordering::Release);
            shared.timing_done.store(true, Ordering::Release);
            shared.timing_queue.notify_one();
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    shared.phase.store(1, Ordering::Release);
    let idle_start = Instant::now();
    while shared.idle_samples.load(Ordering::Acquire) < WAKE_SAMPLES {
        if Instant::now().duration_since(idle_start) >= Duration::from_secs(10) {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    shared.heap_busy_before.store(
        ax_alloc::global_allocator().available_bytes(),
        Ordering::Relaxed,
    );
    shared.phase.store(2, Ordering::Release);
    let busy_start = Instant::now();
    while shared.busy_samples.load(Ordering::Acquire) < WAKE_SAMPLES {
        if Instant::now().duration_since(busy_start) >= Duration::from_secs(10) {
            break;
        }
        sample_stack_sp(&shared.worker_entry_sp, &shared.worker_min_sp);
        shared.infer_running.store(true, Ordering::Release);
        match infer(&model, PARITY_SAMPLE, buffer, Some(shared.as_ref())) {
            Ok((_, _, active)) => {
                shared
                    .max_active_features
                    .fetch_max(active, Ordering::Relaxed);
            }
            Err(error) => {
                shared.infer_running.store(false, Ordering::Release);
                shared.busy_error.store(true, Ordering::Release);
                println!("P4_MODEL_FAILED busy_infer={error}");
                break;
            }
        }
        shared.infer_running.store(false, Ordering::Release);
        spin_loop();
    }
    shared.heap_busy_after.store(
        ax_alloc::global_allocator().available_bytes(),
        Ordering::Relaxed,
    );
    shared.phase.store(3, Ordering::Release);
}

fn stack_used(entry: &AtomicUsize, minimum: &AtomicUsize) -> usize {
    let entry = entry.load(Ordering::Acquire);
    let minimum = minimum.load(Ordering::Acquire);
    if entry == usize::MAX || minimum == usize::MAX || minimum > entry {
        0
    } else {
        entry - minimum
    }
}

// The pinned ticker must preempt the UART/model task on the same run queue;
// request sampling is not a test of two independent tasks on different harts.
#[cfg(feature = "smp")]
fn spawn_model_task(
    name: &str,
    stack_size: usize,
    priority: u8,
    entry: impl FnOnce() + Send + 'static,
) -> ax_runtime::task::thread::ThreadHandle {
    use ax_runtime::task::sched::{CpuId, CpuSet, RtPriority, SchedulePolicy};

    let mut affinity = CpuSet::empty(ax_runtime::CPU_CAPACITY);
    assert!(affinity.insert(CpuId::new(0)));
    ax_runtime::thread::builder(String::from(name))
        .stack_size(stack_size)
        .affinity(affinity)
        .policy(SchedulePolicy::fifo(RtPriority::new(priority).unwrap()))
        .spawn(entry)
        .expect("spawn pinned model task")
}

#[cfg(not(feature = "smp"))]
fn spawn_model_task(
    name: &str,
    stack_size: usize,
    priority: u8,
    entry: impl FnOnce() + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name(String::from(name))
        .stack_size(stack_size)
        .policy(SchedPolicy::Fifo { priority })
        .spawn(entry)
        .expect("spawn model task")
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    #[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
    {
        println!("P4_CUMULATIVE_START");
        #[cfg(feature = "smp")]
        {
            smp_probe::run();
            thread::sleep(Duration::from_millis(200));
            static_pool_probe::run();
        }
        qemu_rv32_sched::run();
        timer_probe::run();
        primitives::run();
        // Joined tasks can still have stacks queued for deferred reclamation.
        thread::sleep(Duration::from_millis(200));
        rtos_perf::run();
        thread::sleep(Duration::from_millis(200));
    }
    thread::set_current_policy(SchedPolicy::Fifo {
        priority: MAIN_PRIORITY,
    })
    .expect("set main FIFO policy");
    println!("P4_MODEL_START");
    println!(
        "WAKE_SAMPLES target={WAKE_SAMPLES} wake_warmup={WAKE_WARMUP} timed_runs={TIMED_RUNS} \
         inference_warmup={WARMUP_RUNS}"
    );
    println!(
        "MODEL_PAYLOAD bytes={} limit={} work_buffer_bytes={} work_limit={}",
        MODEL_PAYLOAD.len(),
        MODEL_LIMIT_BYTES,
        core::mem::size_of::<WorkBuffer>(),
        WORK_BUFFER_LIMIT_BYTES,
    );
    let golden = match Golden::parse(&BOARD_VECTORS) {
        Ok(golden) => golden,
        Err(error) => {
            println!("P4_MODEL_FAILED golden_parse={error}");
            return;
        }
    };
    println!(
        "GOLDEN_PAYLOAD bytes={} vectors={}",
        BOARD_VECTORS.len(),
        golden.count
    );

    let model = match Model::parse(&MODEL_PAYLOAD) {
        Ok(model) => model,
        Err(error) => {
            println!("P4_MODEL_FAILED model_parse={error}");
            return;
        }
    };
    let parity_ok = {
        // SAFETY: main is the only borrower here; the borrow ends at this block.
        let buffer = unsafe { &mut *WORK.as_mut_ptr() };
        check_golden(&model, &golden, buffer)
    };
    if !parity_ok {
        println!("P4_MODEL_FAILED model_parity");
        return;
    }

    let shared = Arc::new(Shared::new());
    let worker_shared = Arc::clone(&shared);
    let worker = spawn_model_task(
        "model-inference",
        WORKER_STACK_SIZE,
        MODEL_PRIORITY,
        move || {
            inference_worker(worker_shared);
        },
    );

    // Wait in one-second slices so a worker that exits without notifying cannot
    // park main forever; the normal path is woken by `notify_one` immediately.
    while !shared.timing_done.load(Ordering::Acquire) {
        if shared.timing_queue.wait_timeout(Duration::from_secs(1)) {
            break;
        }
    }
    if !shared.timing_done.load(Ordering::Acquire) {
        println!("P4_MODEL_FAILED timeout=timing");
        return;
    }
    if shared.timing_runs.load(Ordering::Acquire) != TIMED_RUNS {
        println!(
            "P4_MODEL_FAILED timing_runs={}",
            shared.timing_runs.load(Ordering::Acquire)
        );
        return;
    }
    println!(
        "INFERENCE_TIMING runs={} warmup={} p50_ns={} p95_ns={} max_ns={} \
         source=warm_single_inference",
        shared.timing_runs.load(Ordering::Acquire),
        WARMUP_RUNS,
        shared.timing_p50_ns.load(Ordering::Acquire),
        shared.timing_p95_ns.load(Ordering::Acquire),
        shared.timing_max_ns.load(Ordering::Acquire)
    );

    let ticker_shared = Arc::clone(&shared);
    let ticker = spawn_model_task(
        "model-ticker",
        TICKER_STACK_SIZE,
        TICKER_PRIORITY,
        move || {
            ticker(ticker_shared);
        },
    );

    worker.join().expect("join inference worker");
    ticker.join().expect("join ticker");

    let idle_samples = shared.idle_samples.load(Ordering::Acquire);
    let busy_samples = shared.busy_samples.load(Ordering::Acquire);
    let preempted = shared.preempted_during_inference.load(Ordering::Acquire);
    SCHED_SNAPSHOT
        .idle_samples
        .store(idle_samples, Ordering::Relaxed);
    SCHED_SNAPSHOT.idle_max_us.store(
        shared.idle_max_us.load(Ordering::Acquire),
        Ordering::Relaxed,
    );
    SCHED_SNAPSHOT.idle_overruns.store(
        shared.idle_overruns.load(Ordering::Acquire),
        Ordering::Relaxed,
    );
    SCHED_SNAPSHOT
        .busy_samples
        .store(busy_samples, Ordering::Relaxed);
    SCHED_SNAPSHOT.busy_max_us.store(
        shared.busy_max_us.load(Ordering::Acquire),
        Ordering::Relaxed,
    );
    SCHED_SNAPSHOT.busy_overruns.store(
        shared.busy_overruns.load(Ordering::Acquire),
        Ordering::Relaxed,
    );
    SCHED_SNAPSHOT
        .wakes_overlapping_inference
        .store(preempted, Ordering::Relaxed);
    println!(
        "SCHED_WAKE period_ms={TICK_PERIOD_MS} threshold_us={MAX_WAKE_LATENCY_US} \
         idle_samples={idle_samples} idle_max_us={} idle_overruns={} busy_samples={busy_samples} \
         busy_max_us={} busy_overruns={} preempted_during_inference={preempted}",
        shared.idle_max_us.load(Ordering::Acquire),
        shared.idle_overruns.load(Ordering::Acquire),
        shared.busy_max_us.load(Ordering::Acquire),
        shared.busy_overruns.load(Ordering::Acquire)
    );
    println!(
        "MODEL_FEATURES max_active={}",
        shared.max_active_features.load(Ordering::Acquire)
    );
    let heap_before = shared.heap_timing_before.load(Ordering::Acquire);
    let heap_after = shared.heap_timing_after.load(Ordering::Acquire);
    println!(
        "HEAP after_joins available_bytes={} used_bytes={}",
        ax_alloc::global_allocator().available_bytes(),
        ax_alloc::global_allocator().used_bytes()
    );
    println!("HEAP_TIMING before={heap_before} after={heap_after}");
    println!(
        "HEAP_BUSY before={} after={}",
        shared.heap_busy_before.load(Ordering::Acquire),
        shared.heap_busy_after.load(Ordering::Acquire)
    );
    println!(
        "STACK worker stack_size={WORKER_STACK_SIZE} observed_lower_bound_bytes={} ticker \
         stack_size={TICKER_STACK_SIZE} observed_lower_bound_bytes={} method=entry_sp_minus_min_sp",
        stack_used(&shared.worker_entry_sp, &shared.worker_min_sp),
        stack_used(&shared.ticker_entry_sp, &shared.ticker_min_sp)
    );

    let samples_ok = idle_samples == WAKE_SAMPLES && busy_samples == WAKE_SAMPLES;
    let heap_busy_before = shared.heap_busy_before.load(Ordering::Acquire);
    let heap_busy_after = shared.heap_busy_after.load(Ordering::Acquire);
    let heap_ok = heap_before > 0
        && heap_after > 0
        && heap_busy_before > 0
        && heap_busy_after > 0
        && heap_before == heap_after
        && heap_busy_before == heap_busy_after;
    let latency_ok = shared.idle_overruns.load(Ordering::Acquire) == 0
        && shared.busy_overruns.load(Ordering::Acquire) == 0;
    let no_busy_error = !shared.busy_error.load(Ordering::Acquire);
    let preemption_ok = preempted > 0;
    if parity_ok && samples_ok && preemption_ok && no_busy_error && heap_ok && latency_ok {
        println!("P4_MODEL_OK");
    } else {
        println!(
            "P4_MODEL_FAILED parity={parity_ok} samples={samples_ok} preempted={preempted} \
             busy_error={} heap={heap_ok} latency={latency_ok}",
            shared.busy_error.load(Ordering::Acquire)
        );
    }

    #[cfg(all(target_arch = "riscv32", feature = "p4-freertos"))]
    freertos_probe::run();

    #[cfg(feature = "esp32p4")]
    {
        // Keep the console available to diagnose failed scheduling checks as well.
        drop(shared);
        // SAFETY: both experiment tasks have joined; UART is now the sole borrower.
        let buffer = unsafe { &mut *WORK.as_mut_ptr() };
        uart::serve(&model, buffer);
    }
}
