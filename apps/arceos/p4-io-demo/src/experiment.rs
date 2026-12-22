//! Single-board UART0 experiments. The CPU0 ticker records a full window
//! independently of the UART reader. Only the console exports finished runs.

extern crate alloc;
use alloc::vec::Vec;
use core::time::Duration;

const POINTS: usize = 1000;
const PERIOD_MS: u64 = 10;
const PERIOD: Duration = Duration::from_millis(PERIOD_MS);
// All delays within the 10 s window fit in 24 bits at 1 us resolution.
const SKIP: u32 = 0xff_ffff;
const FRAMES: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Devices,
    Tasks,
    Start { burst: bool },
    Stop,
    Status,
    Export,
    Load { run: u32, seq: usize },
    Invalid,
}

fn request(line: &str) -> Request {
    // The host sends a decimal run ID and a zero-padded three-digit sequence.
    // Leave noncanonical separators and numbers to the full command parser.
    if let Some((run, seq)) = line.strip_prefix("load ").and_then(|s| s.split_once(' '))
        && seq.len() == 3
        && let (Ok(run), Ok(seq)) = (run.parse::<u32>(), seq.parse::<usize>())
    {
        return if run != 0 && seq < FRAMES {
            Request::Load { run, seq }
        } else {
            Request::Invalid
        };
    }
    let mut fields = line.split_whitespace();
    match (fields.next(), fields.next(), fields.next(), fields.next()) {
        (Some("devices"), None, None, None) => Request::Devices,
        (Some("tasks"), None, None, None) => Request::Tasks,
        (Some("exp"), Some("start"), Some(case @ ("idle" | "burst")), None) => Request::Start {
            burst: case == "burst",
        },
        (Some("exp"), Some("stop"), None, None) => Request::Stop,
        (Some("exp"), Some("status"), None, None) => Request::Status,
        (Some("exp"), Some("export"), None, None) => Request::Export,
        (Some("load"), Some(run), Some(seq), None) => match (run.parse(), seq.parse()) {
            (Ok(run), Ok(seq)) if run != 0 && seq < FRAMES => Request::Load { run, seq },
            _ => Request::Invalid,
        },
        _ => Request::Invalid,
    }
}

#[derive(Default)]
struct Rx {
    bytes: u32,
    frames: u32,
    unique: u32,
    reordered: u32,
    previous: Option<usize>,
    overflows: u32,
    discarded: u32,
    rejected: u32,
    tail_bytes: u32,
    tail_overruns: u32,
}

struct Capture {
    run: u32,
    burst: bool,
    active: bool,
    rx: Rx,
    seen: [u8; FRAMES / 8],
}

impl Capture {
    fn new() -> Self {
        Self {
            run: 0,
            burst: false,
            active: false,
            rx: Rx::default(),
            seen: [0; FRAMES / 8],
        }
    }

    fn start(&mut self, burst: bool, recording: &mut Pending) -> Result<(), &'static str> {
        if self.active {
            return Err("EXP_BUSY");
        }
        let next = self.run.checked_add(1).ok_or("EXP_RUN_LIMIT")?;
        if recording.values.len() != POINTS {
            return Err("EXP_BUFFER");
        }
        recording.len = 0;
        recording.harts.fill(0);
        self.run = next;
        self.burst = burst;
        self.active = true;
        self.rx = Rx::default();
        self.seen.fill(0);
        Ok(())
    }

    fn byte(&mut self, discarding: bool) {
        if self.active {
            self.rx.bytes += 1;
            self.rx.discarded += u32::from(discarding);
        }
    }

    // All commands except stop and this round's load frames are silent rejects.
    fn receive(&mut self, req: Request) -> bool {
        if !self.active {
            return false;
        }
        match req {
            Request::Stop => return true,
            Request::Load { run, seq } if self.burst && self.run == run => {
                let byte = &mut self.seen[seq / 8];
                let mask = 1 << (seq % 8);
                self.rx.frames += 1;
                self.rx.unique += u32::from(*byte & mask == 0);
                *byte |= mask;
                if self.rx.previous.is_some_and(|last| seq < last) {
                    self.rx.reordered += 1;
                }
                self.rx.previous = Some(seq);
            }
            _ => self.rx.rejected += 1,
        }
        false
    }
}

struct Pending {
    values: Vec<[u8; 3]>,
    harts: [u8; POINTS / 8],
    len: usize,
}

impl Pending {
    const fn new() -> Self {
        Self {
            values: Vec::new(),
            harts: [0; POINTS / 8],
            len: 0,
        }
    }

    // Allocate after the cumulative checks have released their peak working set.
    fn reserve(&mut self) -> Result<(), alloc::collections::TryReserveError> {
        self.values.try_reserve_exact(POINTS)?;
        self.values.resize(POINTS, [0; 3]);
        Ok(())
    }

    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.values[..self.len]
            .iter()
            .map(|&[a, b, c]| u32::from_le_bytes([a, b, c, 0]))
    }

    // Preserve every planned index, including misses. A stalled console must
    // never overwrite older samples or make an incomplete recording look full.
    fn record(&mut self, delay: Duration, remaining: usize) -> Option<usize> {
        if remaining == 0 || remaining > POINTS - self.len || delay.as_micros() >= SKIP as u128 {
            return None;
        }
        let mut count = 1;
        while count < remaining && PERIOD * (count as u32) < delay {
            count += 1;
        }
        let [a, b, c, _] = (delay.as_micros() as u32).to_le_bytes();
        self.values[self.len] = [a, b, c];
        self.values[self.len + 1..self.len + count].fill([0xff; 3]);
        self.len += count;
        Some(count)
    }
}

// Nearest rank without sorting the only copy of the time series or allocating
// another 4 KiB. The caller excludes skipped releases from the rank.
fn percentile(samples: &Pending, observed: usize, percent: usize) -> Option<u32> {
    if observed == 0 {
        return None;
    }
    let rank = (observed * percent).div_ceil(100);
    let mut low = 0;
    let mut high = SKIP - 1;
    while low < high {
        let mid = low + (high - low) / 2;
        if samples.iter().filter(|&us| us <= mid).count() < rank {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    Some(low)
}

#[cfg(target_arch = "riscv32")]
pub(crate) use board::{Console, observe, register_observer, route};

#[cfg(target_arch = "riscv32")]
mod board {
    use core::{
        fmt,
        hint::black_box,
        mem::size_of,
        sync::atomic::{AtomicBool, Ordering},
        task::Waker,
    };

    use ax_runtime::{
        hal::percpu::this_cpu_id,
        task::{
            runtime::service::current_ktimer_service_thread,
            sched::{CpuId, CpuSet, SchedulePolicy},
            sync::RawSpinLock,
            thread::{
                ThreadHandle,
                current::{current_thread_handle, set_current_thread_affinity},
            },
        },
    };
    use ax_std::{
        os::arceos::api::time::ax_monotonic_time, print, println, sync::Arc, thread,
        time::SoftwareTimer,
    };

    use super::*;
    use crate::line::Command;

    const GROUP: &str = match option_env!("P4_UART_GROUP") {
        Some(group) => group,
        None => "A",
    };
    const COMPUTE_MS: u64 = 1;
    const ITERATIONS: usize = 4096;

    fn cpu(id: Option<usize>) -> &'static str {
        match id {
            Some(0) => "0",
            Some(1) => "1",
            _ => "na",
        }
    }

    struct Latency(Option<u32>);

    impl fmt::Display for Latency {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self.0 {
                Some(us) => us.fmt(f),
                None => f.write_str("na"),
            }
        }
    }

    pub(crate) fn route() -> Result<usize, &'static str> {
        let target = match GROUP {
            "A" => 0,
            "B" | "C" => 1,
            _ => return Err("invalid P4_UART_GROUP"),
        };
        ax_runtime::hal::platform::set_uart_irq_target(target)
            .map_err(|_| "UART route rejected")?;
        Ok(target)
    }

    #[derive(Clone, Copy, Default)]
    struct ResultData {
        start: Duration,
        end: Duration,
        observer: Option<usize>,
        observer_hart: Option<usize>,
        first_wrong_point: usize,
        isr: Option<usize>,
        compute: Option<usize>,
        work: u32,
        late: usize,
        observed: usize,
        failure: Option<&'static str>,
    }

    // Only the UART task starts a run and takes the final snapshot. The ticker
    // acknowledges stop before another run can reuse the shared buffer. Never
    // sleep, run compute, allocate, or print under this lock.
    struct Shared {
        run: u32,
        burst: bool,
        stop: bool,
        done: bool,
        completion: Waker,
        result: ResultData,
    }
    static SHARED: RawSpinLock<Option<Shared>> = RawSpinLock::new(None);
    // The reader alone starts a run. Close the byte and frame counters before
    // cancelling its timer, without taking a cross-hart lock for every byte.
    static CLOSED: AtomicBool = AtomicBool::new(true);
    // The ticker alone writes until done. The sole console reader serializes
    // export and restart, so no stack-sized copy is needed.
    static RECORDING: RawSpinLock<Pending> = RawSpinLock::new(Pending::new());
    static OBSERVER: RawSpinLock<Option<ThreadHandle>> = RawSpinLock::new(None);

    // A cancelled timer may finish an already claimed callback. Only publish
    // work for the run that armed it.
    fn compute(run: u32) {
        let mut x = black_box(0x1234_5678u32);
        for _ in 0..ITERATIONS {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
        }
        black_box(x);
        let mut shared = SHARED.lock_irqsave();
        if let Some(s) = shared.as_mut()
            && s.run == run
            && s.result.end.is_zero()
            && !s.stop
        {
            if s.result.compute.is_none_or(|cpu| cpu == 0) {
                s.result.compute = Some(this_cpu_id());
            }
            s.result.work += 1;
        }
    }
    pub(crate) fn observe() -> bool {
        let (run, burst) = {
            let shared = SHARED.lock_irqsave();
            let Some(s) = shared.as_ref().filter(|s| !s.done) else {
                return false;
            };
            (s.run, s.burst)
        };
        let mut failure = None;
        let timer = burst.then(SoftwareTimer::new);
        if let Some(timer) = &timer
            && timer
                .start_periodic(
                    Duration::from_millis(COMPUTE_MS),
                    Arc::new(move || compute(run)),
                )
                .is_err()
        {
            failure = Some("timer_start");
        }
        let start = ax_monotonic_time();
        SHARED.lock_irqsave().as_mut().unwrap().result.start = start;
        let mut index = 0;
        while failure.is_none() && index < POINTS {
            let deadline = start + PERIOD * (index + 1) as u32;
            thread::sleep_until(deadline);
            let delay = ax_monotonic_time().saturating_sub(deadline);
            let mut shared = SHARED.lock_irqsave();
            let s = shared.as_mut().unwrap();
            let logical = this_cpu_id();
            let hart: usize;
            // SAFETY: P4 runs in M-mode. The IRQ-safe lock pins both reads to this hart.
            unsafe { core::arch::asm!("csrr {}, mhartid", out(reg) hart, options(nomem, nostack)) };
            if hart == 1 {
                RECORDING.lock_irqsave().harts[index / 8] |= 1 << (index % 8);
            }
            if s.result.first_wrong_point == 0 {
                s.result.observer = Some(logical);
                s.result.observer_hart = Some(hart);
                if logical != 0 || hart != 0 {
                    s.result.first_wrong_point = index + 1;
                }
            }
            if s.stop {
                failure = Some("stopped");
                break;
            }
            let Some(count) = RECORDING.lock_irqsave().record(delay, POINTS - index) else {
                failure = Some("sample_out_of_range");
                break;
            };
            index += count;
            s.result.observed += 1;
            s.result.late += usize::from(delay > PERIOD);
        }
        // Close accounting before cancellation. The reader may still be
        // consuming a batch, and a claimed callback may still be in flight.
        CLOSED.store(true, Ordering::Release);
        SHARED.lock_irqsave().as_mut().unwrap().result.end = ax_monotonic_time();
        let isr = ax_runtime::task::diagnostics::rx_wake::last_hart();
        if let Some(timer) = timer
            && !matches!(timer.stop(), Ok(true))
            && failure.is_none()
        {
            failure = Some("timer_stop");
        }
        let mut shared = SHARED.lock_irqsave();
        let s = shared.as_mut().unwrap();

        s.result.isr = isr;
        s.result.failure = failure;
        s.done = true;
        // Publish the durable condition before notifying the console wait queue.
        let completion = s.completion.clone();
        drop(shared);
        completion.wake();
        true
    }

    pub(crate) struct Console {
        target: Option<usize>,
        transport: &'static str,
        worker: Option<ThreadHandle>,
        completion: Option<Waker>,
        capture: Capture,
        result: ResultData,
        consumer: usize,
    }

    impl Console {
        pub(crate) fn new(
            route: usize,
            transport: &'static str,
            completion: Option<Waker>,
        ) -> Self {
            let mut recording = Pending::new();
            if recording.reserve().is_ok() {
                *RECORDING.lock_irqsave() = recording;
            } else {
                println!(
                    "ERR EXP_BUFFER heap_free={}",
                    ax_alloc::global_allocator().available_bytes()
                );
            }
            // Discover the CPU0 timer service before migrating the sole reader.
            let worker =
                current_ktimer_service_thread().and_then(|id| ThreadHandle::lookup(id).ok());
            ax_runtime::task::diagnostics::rx_wake::reader(current_thread_handle().unwrap().id());
            let reader = usize::from(GROUP == "B");
            let pinned = CpuSet::try_singleton(ax_runtime::CPU_CAPACITY, CpuId::new(reader as u32))
                .and_then(set_current_thread_affinity);
            let consumer = this_cpu_id();
            let target = Some(route);
            if pinned.is_err() || consumer != reader {
                println!("P4_UART_ROUTE_ERROR pin consumer to CPU{reader}");
            }
            Self {
                target,
                transport,
                worker: worker.filter(|_| pinned.is_ok() && consumer == reader),
                completion,
                capture: Capture::new(),
                result: ResultData::default(),
                consumer,
            }
        }

        fn available(&self) -> bool {
            self.transport == "uart0-rx-irq"
                && self.target.is_some()
                && self.worker.is_some()
                && self.completion.is_some()
                && RECORDING.lock_irqsave().values.len() == POINTS
        }

        pub(crate) fn finished(&self) -> bool {
            SHARED.lock_irqsave().as_ref().is_some_and(|s| s.done)
        }

        pub(crate) fn active(&self) -> bool {
            self.capture.active
        }

        fn closed(&self) -> bool {
            CLOSED.load(Ordering::Acquire)
        }

        pub(crate) fn byte(&mut self, discarding: bool) {
            if self.active() && self.closed() {
                self.capture.rx.tail_bytes += 1;
            } else {
                self.capture.byte(discarding);
            }
        }

        pub(crate) fn overflow(&mut self) {
            if self.closed() {
                self.capture.rx.tail_overruns += 1;
            } else {
                self.capture.rx.overflows += 1;
            }
        }

        pub(crate) fn handle(&mut self, command: &Command<'_>, live: bool) -> bool {
            let req = match command {
                Command::Experiment(line) => request(line),
                Command::Demo("stop") if self.active() => Request::Stop,
                _ if self.active() => Request::Invalid,
                _ => return false,
            };
            if self.active() {
                // Sample where frames are consumed, retaining any migration.
                if self.consumer == usize::from(GROUP == "B") {
                    self.consumer = this_cpu_id();
                }
                if !self.closed() && self.capture.receive(req) {
                    SHARED.lock_irqsave().as_mut().unwrap().stop = true;
                }
                return true;
            }
            match req {
                Request::Devices => {
                    println!(
                        "P4_DEVICES v=1 group={GROUP} transport={} irq_target={} isr_cpu={} \
                         consumer_cpu={} experiment={} clock=systimer heap_free={}",
                        self.transport,
                        cpu(self.target),
                        cpu(ax_runtime::task::diagnostics::rx_wake::last_hart()),
                        this_cpu_id(),
                        u8::from(self.available()),
                        ax_alloc::global_allocator().available_bytes()
                    );
                }
                Request::Tasks => {
                    let observer = OBSERVER.lock_irqsave().clone();
                    task("observer", observer.as_ref(), self.result.observer);
                    task(
                        "consumer",
                        current_thread_handle().ok().as_ref(),
                        Some(this_cpu_id()),
                    );
                    task("compute", self.worker.as_ref(), self.result.compute);
                    let trace = ax_runtime::task::diagnostics::rx_wake::snapshot();
                    println!("P4_WAKE {trace:?}");
                    println!("P4_TASKS_END v=1");
                }
                Request::Start { .. } if live => {
                    println!("ERR EXP_LIVE_BUSY");
                }
                Request::Start { .. } if !self.available() => {
                    println!("ERR EXP_UNAVAILABLE");
                }
                Request::Start { burst } => self.start(burst),
                Request::Status => self.summary("STATUS"),
                Request::Export if self.capture.run != 0 => self.export(),
                Request::Export | Request::Stop => {
                    println!("ERR EXP_STATE");
                }
                Request::Load { .. } | Request::Invalid => {
                    println!("ERR EXP_COMMAND");
                }
            }
            true
        }

        #[inline(never)]
        fn start(&mut self, burst: bool) {
            let started = self.capture.start(burst, &mut RECORDING.lock_irqsave());
            if let Err(error) = started {
                println!("ERR {error}");
                return;
            }
            self.consumer = this_cpu_id();
            let run = self.capture.run;
            println!(
                "P4_EXP_START v=1 run={run} group={GROUP} case={} period_ms={PERIOD_MS} \
                 planned={POINTS} unit=us buffer_bytes={} compute_ms={COMPUTE_MS} \
                 iterations={ITERATIONS}",
                self.case(),
                size_of::<Capture>() + size_of::<Shared>() + size_of::<Pending>() + POINTS * 3
            );
            CLOSED.store(false, Ordering::Release);
            *SHARED.lock_irqsave() = Some(Shared {
                run,
                burst,
                stop: false,
                done: false,
                completion: self.completion.clone().expect("IRQ experiment"),
                result: ResultData::default(),
            });
        }

        pub(crate) fn poll(
            &mut self,
            input: Option<&ax_runtime::console::TaskConsoleInput>,
        ) -> bool {
            if !self.active() {
                return false;
            }
            let mut shared = SHARED.lock_irqsave();
            let s = shared.as_mut().unwrap();
            if !s.done {
                return false;
            }
            self.result = s.result;
            *shared = None;
            drop(shared);
            self.capture.active = false;
            if self.result.failure.is_none() {
                if self.result.observer != Some(0)
                    || self.result.observer_hart != Some(0)
                    || self.result.first_wrong_point != 0
                    || self.result.isr != self.target
                    || self.consumer != usize::from(GROUP == "B")
                {
                    self.result.failure = Some("cpu");
                } else if self.capture.burst && self.result.compute != Some(0) {
                    self.result.failure = Some("compute");
                } else if self.capture.burst && self.capture.rx.unique == 0 {
                    self.result.failure = Some("no_frames");
                } else if RECORDING.lock_irqsave().len != POINTS {
                    self.result.failure = Some("short");
                }
            }
            // Do not let queued load frames execute as commands after DONE. The
            // sender waits for DONE before sending the next control frame.
            let input = input.expect("IRQ experiment");
            let mut tail = [ax_runtime::console::RxItem::default(); 64];
            for _ in 0..16 {
                let n = input.try_read(&mut tail);
                if n == 0 {
                    break;
                }
                for item in &tail[..n] {
                    match item {
                        ax_runtime::console::RxItem::Byte { .. } => self.capture.rx.tail_bytes += 1,
                        ax_runtime::console::RxItem::Overrun => self.capture.rx.tail_overruns += 1,
                    }
                }
            }
            self.summary("DONE");
            true
        }

        fn case(&self) -> &'static str {
            if self.capture.burst { "burst" } else { "idle" }
        }

        fn summary(&self, tag: &str) {
            let run = self.capture.run;
            let state = if run == 0 {
                "idle"
            } else if self.result.failure.is_some() {
                "incomplete"
            } else {
                "complete"
            };
            let observed = self.result.observed;
            let skipped = RECORDING.lock_irqsave().len - observed;
            println!(
                "P4_EXP_{tag} v=1 run={run} state={state} observed={observed} skipped={skipped} \
                 reason={}",
                self.result.failure.unwrap_or("none")
            );
        }

        fn export(&self) {
            let c = &self.capture;
            let run = c.run;
            let recording = RECORDING.lock_irqsave();
            let samples = &*recording;
            let r = &self.result;
            let n = r.observed;
            let latency = |p| Latency(percentile(samples, n, p));
            let (p50, p99, max, len) = (latency(50), latency(99), latency(100), samples.len);
            drop(recording);
            println!(
                "P4_EXP_REPORT v=1 run={run} group={GROUP} case={} period_ms={PERIOD_MS} \
                 planned={POINTS} observed={n} skipped={} late_over_period={} p50_us={} p99_us={} \
                 max_us={} window_ms={} start_us={} observer_cpu={} consumer_cpu={} isr_cpu={} \
                 compute_cpu={} work={} unit=us observer_hart={} first_wrong_point={}",
                self.case(),
                len - n,
                r.late,
                p50,
                p99,
                max,
                r.end.saturating_sub(r.start).as_millis(),
                r.start.as_micros(),
                cpu(r.observer),
                self.consumer,
                cpu(r.isr),
                cpu(r.compute),
                r.work,
                cpu(r.observer_hart),
                r.first_wrong_point,
            );
            let rx = &c.rx;
            println!(
                "P4_EXP_RX v=1 run={run} rx_bytes={} frames={} unique={} duplicate={} \
                 reordered={} overflows={} discarded_bytes={} rejected={} tail_bytes={} \
                 tail_overruns={}",
                rx.bytes,
                rx.frames,
                rx.unique,
                rx.frames - rx.unique,
                rx.reordered,
                rx.overflows,
                rx.discarded,
                rx.rejected,
                rx.tail_bytes,
                rx.tail_overruns,
            );
            for first in (1..=len).step_by(32) {
                print!("P4_EXP_DATA v=1 run={run} first={first} us=");
                for i in 0..32.min(len - first + 1) {
                    let [a, b, c] = RECORDING.lock_irqsave().values[first - 1 + i];
                    let us = u32::from_le_bytes([a, b, c, 0]);
                    let sep = if i == 0 { "" } else { "," };
                    if us == SKIP {
                        print!("{sep}x");
                    } else {
                        print!("{sep}{us}");
                    }
                }
                println!();
            }
            print!("P4_EXP_SEEN v=1 run={run} bits=");
            for byte in c.seen {
                print!("{byte:02x}");
            }
            println!();
            print!("P4_HARTS run={run} bits=");
            for i in 0..len.div_ceil(8) {
                let bits = RECORDING.lock_irqsave().harts[i];
                print!("{bits:02x}");
            }
            println!();
            self.summary("END");
        }
    }

    pub(crate) fn register_observer(handle: ThreadHandle) {
        *OBSERVER.lock_irqsave() = Some(handle);
    }

    fn task(name: &str, handle: Option<&ThreadHandle>, actual: Option<usize>) {
        let Some(handle) = handle else {
            println!("P4_TASK v=1 name={name} state=unavailable");
            return;
        };
        let affinity = handle.affinity().ok().and_then(|set| {
            let mut cpus = set.iter();
            let first = cpus.next()?;
            cpus.next().is_none().then_some(first.as_usize())
        });
        let SchedulePolicy::Fifo { priority } = handle.base_policy() else {
            println!(
                "P4_TASK v=1 name={name} policy=other state={:?}",
                handle.state()
            );
            return;
        };
        println!(
            "P4_TASK v=1 name={name} policy=fifo priority={} affinity={} cpu={} state={:?} \
             assigned={}",
            priority.get(),
            cpu(affinity),
            cpu(actual),
            handle.state(),
            cpu(handle.assigned_cpu().map(|id| id.as_usize()))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_frames_match_general_parser_across_run_and_sequence_boundaries() {
        for run in [0, 1, 10, u32::MAX] {
            for seq in 0..=FRAMES {
                assert_eq!(
                    request(&format!("load {run} {seq:03}")),
                    request(&format!("load\t{run}\t{seq}"))
                );
            }
        }
        assert_eq!(request("load 4294967296 000"), Request::Invalid);
        assert_eq!(request("load 1 00x"), Request::Invalid);
        assert_eq!(request("load 1 003 extra"), Request::Invalid);
    }

    #[test]
    fn preserves_a_full_window_without_console_reads() {
        let mut recording = Pending::new();
        recording.reserve().unwrap();
        for i in 0..POINTS {
            assert_eq!(
                recording.record(Duration::from_micros(i as u64), POINTS - i),
                Some(1),
                "release {i}"
            );
        }
        assert_eq!(recording.len, POINTS);
        assert_eq!(recording.record(Duration::ZERO, 1), None);
        assert!(recording.iter().eq(0..POINTS as u32));
        assert_eq!(percentile(&recording, POINTS, 99), Some(989));
    }

    #[test]
    fn strict_release_boundary_and_nearest_rank_exclude_skips() {
        let mut recording = Pending::new();
        recording.reserve().unwrap();
        assert_eq!(
            recording.record(Duration::from_micros(SKIP as u64), POINTS),
            None
        );
        assert_eq!(
            recording.record(Duration::from_micros(SKIP as u64 - 1), 1),
            Some(1)
        );
        assert_eq!(recording.iter().next(), Some(SKIP - 1));
        recording.len = 0;
        recording.harts.fill(0);
        for us in [10000, 21000, 0, 10] {
            recording
                .record(Duration::from_micros(us), POINTS - recording.len)
                .unwrap();
        }
        assert!(recording.iter().eq([10000, 21000, SKIP, SKIP, 0, 10]));
        assert_eq!(percentile(&recording, 4, 50), Some(10));
        assert_eq!(percentile(&recording, 4, 100), Some(21000));
        assert_eq!(percentile(&Pending::new(), 0, 50), None);
    }

    #[test]
    fn rejects_bad_and_stale_frames_and_clears_previous_run_on_restart() {
        let mut c = Capture::new();
        let mut recording = Pending::new();
        recording.reserve().unwrap();
        c.start(true, &mut recording).unwrap();
        assert_eq!(c.start(false, &mut recording), Err("EXP_BUSY"));
        for line in [
            "exp start idle",
            "load 1 400",
            "load 1 -1",
            "load 1 2 extra",
            "load 0 1",
            "load 2 001",
        ] {
            assert!(!c.receive(request(line)));
        }
        assert_eq!(c.rx.rejected, 6);
        c.rx.overflows += 1;
        for _ in b"tail\n" {
            c.byte(true);
        }
        for line in ["load 1 399", "load 1 000", "load 1 000"] {
            for _ in line.bytes() {
                c.byte(false);
            }
            c.byte(false);
            assert!(!c.receive(request(line)));
        }
        assert_eq!((c.rx.discarded, c.rx.bytes), (5, 38));
        assert_eq!((c.rx.frames, c.rx.unique, c.rx.reordered), (3, 2, 1));
        assert_eq!((c.seen[0], c.seen[49]), (1, 128));
        assert!(c.receive(request("exp stop")));
        recording.record(PERIOD, POINTS).unwrap();
        c.active = false;
        // A frame parsed after close must not alter the exported bitmap.
        assert!(!c.receive(request("load 1 001")));
        assert_eq!((c.rx.frames, c.rx.unique, c.seen[0]), (3, 2, 1));
        c.start(false, &mut recording).unwrap();
        assert!(!c.receive(request("load 1 001")));
        assert_eq!(
            (
                recording.len,
                c.rx.unique,
                c.rx.bytes,
                c.rx.overflows,
                c.run
            ),
            (0, 0, 0, 0, 2)
        );
        assert!(c.seen.iter().all(|&b| b == 0));
    }
}
