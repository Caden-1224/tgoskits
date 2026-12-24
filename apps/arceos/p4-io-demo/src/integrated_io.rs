//! Read-only CPU/GDMA comparison driven by the existing serial console.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};

use ax_runtime::{
    hal::percpu::this_cpu_id,
    p4_gdma::{self, GUARD, ResultKind},
    p4_sdmmc::{self, Reader},
    task::{
        sched::{CpuId, CpuSet, RtPriority, SchedulePolicy},
        sync::RawSpinLock,
        thread::{TaskError, ThreadHandle},
    },
};
use ax_std::{
    println,
    string::String,
    sync::{Arc, EventGroup, EventWaitMode, Mutex, Queue},
    time::Duration,
    vec::Vec,
};

use super::line::IoMode;

const PERIOD: Duration = Duration::from_millis(10);
const POINTS: usize = 300;
const WINDOW_US: u64 = POINTS as u64 * 10_000;
const DEPTH: usize = 2;
const BLOCKS: u8 = 4;
const BYTES: usize = BLOCKS as usize * 512;
const MEDIA_BLOCKS: u64 = 30_535_680;
const LBA: u64 = MEDIA_BLOCKS - BLOCKS as u64;
// Reference captured from the four separate #56 CMD17 reads on this card.
const REFERENCE: [u32; 4] = [0x2e65b162, 0x3d0db017, 0xc9833f11, 0x193b31b0];
const IO_WAIT: Duration = Duration::from_secs(2);
const ARM: u32 = 1;
const GO: u32 = 2;
const TICK_DONE: u32 = 4;
const ABORT_START: u32 = 8;
const SKIP: u32 = u32::MAX;

static MEMORY_READY: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static RUN: RawSpinLock<Option<Arc<Run>>> = RawSpinLock::new(None);
static NEXT_RUN: AtomicUsize = AtomicUsize::new(1);

#[derive(Default, Clone, Copy)]
struct Trace {
    seq: usize,
    read_us: u64,
    copy_us: u64,
    enqueue_us: u64,
    resume_us: u64,
    check_us: u64,
    read_hart: usize,
    copy_hart: usize,
    check_hart: usize,
    sd_irq_hart: usize,
    gdma_irq_hart: Option<usize>,
    sd_gen: u32,
    gdma_gen: u32,
    trace_clock_us: u64,
}

#[derive(Clone, Copy)]
enum Work {
    Verify { index: usize, trace: Trace },
    End(&'static str),
}

#[derive(Default)]
struct Progress {
    in_window: usize,
    tail: usize,
    first: Option<Trace>,
    result: Option<&'static str>,
    error: Option<&'static str>,
}

struct Run {
    id: usize,
    mode: IoMode,
    timeout_probe: bool,
    reader_cpu: usize,
    events: EventGroup,
    checker: RawSpinLock<Option<ThreadHandle>>,
    free: Queue<usize, DEPTH>,
    ready: Queue<Work, DEPTH>,
    progress: RawSpinLock<Progress>,
    slots: [Mutex<Vec<u8>>; DEPTH],
    samples: RawSpinLock<Sampler>,
    start: AtomicU64,
    stop_at: AtomicU64,
    queue_high: AtomicUsize,
    last_report: AtomicUsize,
    background_start: AtomicUsize,
    background_end: AtomicUsize,
}

impl Run {
    fn end(&self) -> u64 {
        let end = self.start.load(Acquire) + WINDOW_US;
        let stop = self.stop_at.load(Acquire);
        if stop == 0 { end } else { end.min(stop) }
    }

    fn stop(&self) {
        let _ = self.stop_at.compare_exchange(0, now_us(), AcqRel, Acquire);
    }

    fn error(&self, error: &'static str) {
        let mut progress = self.progress.lock_irqsave();
        progress.error.get_or_insert(error);
        self.stop();
    }
}

struct Sampler {
    used: usize,
    skips: usize,
    max: u32,
    values: Vec<u32>,
}

impl Sampler {
    fn new() -> Result<Self, &'static str> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(POINTS)
            .map_err(|_| "sample_memory")?;
        values.resize(POINTS, 0);
        Ok(Self {
            used: 0,
            skips: 0,
            max: 0,
            values,
        })
    }

    fn record(&mut self, late_us: u64, points_due: usize) -> usize {
        let advance = points_due.min(POINTS - self.used);
        if advance == 0 {
            return 0;
        }
        let value = late_us.min(u64::from(SKIP - 1)) as u32;
        self.values[self.used] = value;
        self.values[self.used + 1..self.used + advance].fill(SKIP);
        self.skips += advance - 1;
        self.used += advance;
        self.max = self.max.max(value);
        advance
    }
}

fn now_us() -> u64 {
    ax_runtime::hal::time::monotonic_time_nanos() / 1000
}

/// Called once by the console, after startup checks have run with the base heap.
pub(super) fn init_memory() {
    if let Some(region) = axplat_esp32p4::io_heap_region() {
        // SAFETY: the linker reserves the entire range, and the BSP checks the
        // ROM's fixed L2 partition before returning it. The console adds it once.
        if let Ok(bytes) =
            unsafe { ax_alloc::global_add_memory_compact(region.start, region.end - region.start) }
        {
            MEMORY_READY.store(true, Release);
            println!("P4_IO_MEMORY bytes={bytes}");
        }
    }
}

pub(super) fn active() -> bool {
    ACTIVE.load(Acquire)
}

fn current() -> Option<Arc<Run>> {
    RUN.lock_irqsave().clone()
}

fn spawn(
    name: &str,
    cpu: usize,
    stack: usize,
    priority: u8,
    entry: impl FnOnce() + Send + 'static,
) -> Result<ThreadHandle, TaskError> {
    let mut affinity = CpuSet::empty(ax_runtime::CPU_CAPACITY);
    assert!(affinity.insert(CpuId::new(cpu as u32)));
    ax_runtime::thread::builder(String::from(name))
        .stack_size(stack)
        .affinity(affinity)
        .policy(SchedulePolicy::fifo(RtPriority::new(priority).unwrap()))
        .spawn(entry)
}

pub(super) fn start(mode: IoMode, timeout_probe: bool) -> Result<(), &'static str> {
    if active() {
        return Err("io_active");
    }
    if !MEMORY_READY.load(Acquire) {
        return Err("io_memory_unavailable");
    }
    let reader_cpu = ax_runtime::hal::cpu_num() - 1;
    let slots = [const { Mutex::new(Vec::new()) }; DEPTH];
    if mode != IoMode::Idle {
        for slot in &slots {
            let mut data = slot.lock();
            data.try_reserve_exact(BYTES).map_err(|_| "slot_memory")?;
            data.resize(BYTES, 0);
        }
    }
    let run = Arc::new(Run {
        id: NEXT_RUN.fetch_add(1, Relaxed),
        mode,
        timeout_probe,
        reader_cpu,
        events: EventGroup::new(0),
        checker: RawSpinLock::new(None),
        free: Queue::new(),
        ready: Queue::new(),
        progress: RawSpinLock::new(Progress::default()),
        slots,
        samples: RawSpinLock::new(Sampler::new()?),
        start: AtomicU64::new(0),
        stop_at: AtomicU64::new(0),
        queue_high: AtomicUsize::new(0),
        last_report: AtomicUsize::new(0),
        background_start: AtomicUsize::new(0),
        background_end: AtomicUsize::new(0),
    });
    for index in 0..DEPTH {
        run.free
            .send(index, Some(Duration::ZERO))
            .map_err(|_| "free_queue")?;
    }
    let reader_run = Arc::clone(&run);
    let reader = spawn("io-read", reader_cpu, 10 * 1024, 2, move || {
        produce(&reader_run)
    })
    .map_err(|_| "reader_spawn")?;
    // Retain join ownership if creation of the second worker fails.
    let reader = Arc::new(RawSpinLock::new(Some(reader)));
    let check_reader = Arc::clone(&reader);
    let check_run = Arc::clone(&run);
    // Drain short verification jobs ahead of the background/demo tasks,
    // while always letting the FIFO 10 ticker preempt them.
    let checker = match spawn("io-check", 0, 6 * 1024, 8, move || {
        check(&check_run, &check_reader)
    }) {
        Ok(checker) => checker,
        Err(_) => {
            run.events.set(ABORT_START);
            let reader = reader.lock_irqsave().take().expect("unclaimed reader");
            let _ = reader.join();
            return Err("checker_spawn");
        }
    };
    *run.checker.lock_irqsave() = Some(checker);
    let id = run.id;
    println!(
        "P4_IO_START run={id} mode={} planned={POINTS} period_ms=10 lba={LBA} blocks={BLOCKS} \
         read_hart={reader_cpu} check_hart=0 queue_depth={DEPTH} start_kind={}",
        mode.label(),
        if timeout_probe {
            "timeout_probe"
        } else {
            "normal"
        }
    );
    *RUN.lock_irqsave() = Some(Arc::clone(&run));
    ACTIVE.store(true, Release);
    run.events.set(ARM);
    Ok(())
}

pub(super) fn request_stop() -> bool {
    if let Some(run) = current() {
        run.stop();
        true
    } else {
        false
    }
}

/// Called by the existing CPU0 FIFO10 ticker. During a run keep the original
/// 10 ms lattice, recording missed deadlines instead of rescheduling from now.
pub(super) fn tick(deadline: Duration, resumed: Duration) -> Option<Duration> {
    if !active() {
        return None;
    }
    let run = current()?;
    let bits = run.events.bits();
    if bits & ARM == 0 || bits & TICK_DONE != 0 {
        return None;
    }
    let us = resumed.as_micros() as u64;
    if bits & GO == 0 {
        run.background_start.store(super::demo::blinks(), Relaxed);
        run.start.store(us, Release);
        run.events.set(GO);
        return Some(resumed);
    }
    let until = run.end();
    let expected = deadline.as_micros() as u64;
    // Count an overdue mark only if its planned time was inside this run.
    if expected <= until {
        let due = (us.min(until).saturating_sub(expected) / 10_000) as usize + 1;
        run.samples
            .lock_irqsave()
            .record(us.saturating_sub(expected), due);
    }
    if us >= until {
        run.background_end.store(super::demo::blinks(), Relaxed);
        run.events.set(TICK_DONE);
    }
    let periods = (resumed.saturating_sub(deadline).as_micros() / 10_000) as u32;
    Some(deadline + PERIOD * periods)
}

fn wait_for_start(run: &Run) -> bool {
    run.events
        .wait(GO | ABORT_START, EventWaitMode::Any, false, Some(IO_WAIT))
        .is_ok_and(|bits| bits & GO != 0)
}

fn produce(run: &Run) {
    if !wait_for_start(run) {
        return;
    }
    let outcome = match run.mode {
        IoMode::Idle => "pass",
        _ => match read_and_copy(run) {
            Ok(value) => value,
            Err(error) => {
                run.error(error);
                "error"
            }
        },
    };
    if run.ready.send(Work::End(outcome), Some(IO_WAIT)).is_err() {
        run.error("ready_end");
    }
}

fn read_and_copy(run: &Run) -> Result<&'static str, &'static str> {
    if this_cpu_id() != run.reader_cpu {
        return Err("reader_hart");
    }
    let mut card = Reader::open().map_err(|_| "identify")?;
    if card.num_blocks() != MEDIA_BLOCKS {
        return Err("reference_geometry");
    }
    let mut source = [0; BYTES];
    let mut seq = 0;
    while now_us() < run.end() {
        let index = run.free.recv(Some(IO_WAIT)).map_err(|_| "free_timeout")?;
        if now_us() >= run.end() {
            release(run, index)?;
            break;
        }
        seq += 1;
        let report = card.read(LBA, BLOCKS, run.timeout_probe, |bytes| {
            source.copy_from_slice(bytes)
        });
        let sd = match report {
            Ok(report) if !run.timeout_probe => report,
            Err(p4_sdmmc::Error::Timeout {
                resume_hart,
                elapsed_us,
            }) if run.timeout_probe && resume_hart == run.reader_cpu && elapsed_us >= 250_000 => {
                release(run, index)?;
                run.stop();
                return Ok("timeout");
            }
            Err(_) | Ok(_) => {
                release(run, index)?;
                return Err("read");
            }
        };
        let read_us = now_us();
        let copy = copy_to_slot(run.mode, &source, &run.slots[index]);
        let (gdma_irq_hart, gdma_gen) = match copy {
            Ok(copy) => copy,
            Err(error) => {
                release(run, index)?;
                return Err(error);
            }
        };
        let copy_us = now_us();
        let copy_hart = this_cpu_id();
        if sd.resume_hart != run.reader_cpu || copy_hart != run.reader_cpu {
            release(run, index)?;
            return Err("copy_hart");
        }
        let enqueue_us = now_us();
        let trace = Trace {
            seq,
            read_us,
            copy_us,
            enqueue_us,
            read_hart: sd.resume_hart,
            copy_hart,
            sd_irq_hart: sd.irq_hart,
            gdma_irq_hart,
            sd_gen: sd.generation,
            gdma_gen,
            trace_clock_us: now_us() - enqueue_us,
            ..Trace::default()
        };
        run.ready
            .send(Work::Verify { index, trace }, Some(IO_WAIT))
            .map_err(|_| {
                let _ = release(run, index);
                "ready_timeout"
            })?;
        run.queue_high.fetch_max(run.ready.len().max(1), Relaxed);
    }
    Ok("pass")
}

fn copy_to_slot(
    mode: IoMode,
    source: &[u8; BYTES],
    slot: &Mutex<Vec<u8>>,
) -> Result<(Option<usize>, u32), &'static str> {
    let fill = |src: &mut [u8; p4_gdma::WINDOW], dst: &mut [u8; p4_gdma::WINDOW]| {
        src.fill(0xa5);
        dst.fill(0x5a);
        src[GUARD..GUARD + BYTES].copy_from_slice(source);
    };
    let mut guards_ok = false;
    let inspect = |src: &[u8; p4_gdma::WINDOW], dst: &[u8; p4_gdma::WINDOW]| {
        let range = GUARD..GUARD + BYTES;
        guards_ok = src[..GUARD]
            .iter()
            .chain(&src[range.end..])
            .all(|&b| b == 0xa5)
            && dst[..GUARD]
                .iter()
                .chain(&dst[range.end..])
                .all(|&b| b == 0x5a)
            && &src[range.clone()] == source;
        slot.lock().copy_from_slice(&dst[range]);
    };
    let metadata = if mode == IoMode::Cpu {
        p4_gdma::copy_cpu(BYTES, fill, inspect).map_err(|_| "cpu_copy")?;
        (None, 0)
    } else {
        let report = p4_gdma::copy(BYTES, Duration::from_millis(500), fill, inspect)
            .map_err(|_| "gdma_copy")?;
        let irq = report.irq.ok_or("gdma_irq")?;
        if report.result != ResultKind::Copied
            || report.submit_hart != report.resumes_hart
            || report.notifications != 1
        {
            return Err("gdma_completion");
        }
        (Some(irq.hart), report.generation)
    };
    if !guards_ok {
        return Err("copy_guards");
    }
    Ok(metadata)
}

fn release(run: &Run, index: usize) -> Result<(), &'static str> {
    run.free
        .send(index, Some(Duration::ZERO))
        .map_err(|_| "slot_return")
}

fn check(run: &Run, reader: &RawSpinLock<Option<ThreadHandle>>) {
    let mut count = 0;
    let outcome = loop {
        match run.ready.recv(Some(IO_WAIT)) {
            Ok(Work::Verify { index, mut trace }) => {
                trace.resume_us = now_us();
                trace.check_hart = this_cpu_id();
                let data = run.slots[index].lock();
                let matches = data
                    .as_chunks::<512>()
                    .0
                    .iter()
                    .zip(REFERENCE)
                    .all(|(sector, expected)| p4_sdmmc::block_crc32(sector) == expected);
                drop(data);
                trace.check_us = now_us();
                count += 1;
                if release(run, index).is_err()
                    || !matches
                    || trace.check_hart != 0
                    || trace.seq != count
                {
                    run.error("verify");
                    continue;
                }
                let mut progress = run.progress.lock_irqsave();
                if trace.check_us <= run.end() {
                    progress.in_window += BYTES;
                } else {
                    progress.tail += BYTES;
                }
                progress.first.get_or_insert(trace);
            }
            Ok(Work::End(outcome)) => break outcome,
            Err(_) => {
                run.error("checker_timeout");
                break "error";
            }
        }
    };
    let reader = reader.lock_irqsave().take().expect("reader handle");
    if reader.join().is_err() || run.free.len() != DEPTH || !run.ready.is_empty() {
        run.error("drain");
    }
    if run
        .events
        .wait(
            TICK_DONE,
            EventWaitMode::All,
            false,
            Some(Duration::from_secs(5)),
        )
        .is_err()
    {
        run.error("ticker_timeout");
    }
    let mut progress = run.progress.lock_irqsave();
    let result = if progress.error.is_some() {
        "error"
    } else if outcome == "timeout" {
        "timeout"
    } else if run.stop_at.load(Acquire) != 0 {
        "cancelled"
    } else if run.mode != IoMode::Idle && progress.in_window == 0 {
        "error"
    } else {
        "pass"
    };
    if result == "error" && progress.error.is_none() {
        progress.error = Some("no_verified_bytes");
    }
    progress.result = Some(result);
}

pub(super) fn status() {
    if let Some(run) = current() {
        let samples = run.samples.lock_irqsave().used;
        let progress = run.progress.lock_irqsave();
        let bytes = progress.in_window;
        drop(progress);
        println!(
            "P4_IO_STATUS run={} mode={} state={} samples={samples} verified_bytes={bytes}",
            run.id,
            run.mode.label(),
            if run.stop_at.load(Acquire) == 0 {
                "running"
            } else {
                "draining"
            }
        );
    } else {
        println!("P4_IO_STATUS run=0 state=ready");
    }
}

pub(super) fn poll() {
    if !active() {
        return;
    }
    let Some(run) = current() else {
        return;
    };
    let progress = run.progress.lock_irqsave();
    let (bytes, tail, first, result, error) = (
        progress.in_window,
        progress.tail,
        progress.first,
        progress.result,
        progress.error,
    );
    drop(progress);
    let (used, skips, max_us) = {
        let sampler = run.samples.lock_irqsave();
        (sampler.used, sampler.skips, sampler.max)
    };
    let id = run.id;
    let mode = run.mode.label();
    let queue_high = run.queue_high.load(Relaxed);
    if let Some(result) = result {
        // Reclaim the checker before acknowledging completion. On a single
        // hart the UART can accept the next run before the reaper gets CPU time.
        let checker = run.checker.lock_irqsave().take().expect("checker handle");
        let (result, error) = if checker.join().is_ok() {
            (result, error)
        } else {
            ("error", error.or(Some("checker_join")))
        };
        if let Some(t) = first {
            let gdma = t
                .gdma_irq_hart
                .map_or("-", |hart| if hart == 0 { "0" } else { "1" });
            println!(
                "P4_IO_TXN run={id} seq={} lba={LBA} read_us={} copy_us={} enqueue_us={} \
                 resume_us={} check_us={} read_hart={} copy_hart={} check_hart={} sd_irq_hart={} \
                 gdma_irq_hart={gdma} sd_gen={} gdma_gen={} trace_clock_us={}",
                t.seq,
                t.read_us,
                t.copy_us,
                t.enqueue_us,
                t.resume_us,
                t.check_us,
                t.read_hart,
                t.copy_hart,
                t.check_hart,
                t.sd_irq_hart,
                t.sd_gen,
                t.gdma_gen,
                t.trace_clock_us
            );
        }
        let (p50, p99) = export_samples(&run, used, skips);
        let duration = run.end().saturating_sub(run.start.load(Acquire));
        let background = run
            .background_end
            .load(Relaxed)
            .saturating_sub(run.background_start.load(Relaxed));
        println!(
            "P4_IO_RESULT run={id} mode={mode} result={result} planned={POINTS} samples={} \
             skips={skips} p50_us={p50} p99_us={p99} max_us={max_us} verified_bytes={bytes} \
             tail_bytes={tail} duration_us={duration} queue_high={queue_high} \
             background={background} errors={} error={} queue_free={}",
            used - skips,
            usize::from(error.is_some()),
            error.unwrap_or("-"),
            run.free.len()
        );
        *RUN.lock_irqsave() = None;
        ACTIVE.store(false, Release);
    } else if used / 100 > run.last_report.load(Relaxed) {
        run.last_report.store(used / 100, Relaxed);
        println!(
            "P4_IO_PROGRESS run={id} mode={mode} samples={} verified_bytes={bytes} blocks={} \
             queue_high={queue_high} max_us={max_us}",
            used - skips,
            bytes / 512
        );
    }
}

fn export_samples(run: &Run, used: usize, skips: usize) -> (u32, u32) {
    use core::fmt::{self, Display, Formatter};
    struct Values<'a>(&'a [u32]);
    impl Display for Values<'_> {
        fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
            for (i, &value) in self.0.iter().enumerate() {
                if i > 0 {
                    f.write_str(",")?;
                }
                if value == SKIP {
                    f.write_str("-")?;
                } else {
                    write!(f, "{value}")?;
                }
            }
            Ok(())
        }
    }
    // The ticker has published TICK_DONE and will no longer write the samples.
    let id = run.id;
    let mut lookup = [0; POINTS];
    lookup[..used].copy_from_slice(&run.samples.lock_irqsave().values[..used]);
    for (i, chunk) in lookup[..used].chunks(24).enumerate() {
        println!(
            "P4_IO_SAMPLES run={id} offset={} values={}",
            i * 24,
            Values(chunk)
        );
    }
    lookup[..used].sort_unstable();
    let valid = used - skips;
    if valid == 0 {
        return (0, 0);
    }
    (
        lookup[(valid * 50).div_ceil(100) - 1],
        lookup[(valid * 99).div_ceil(100) - 1],
    )
}
