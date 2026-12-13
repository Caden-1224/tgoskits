//! UART and wake-latency sampling run in separate FIFO tasks.

use core::fmt;

use ax_std::os::arceos::api::modules::ax_hal::console;

use super::{
    AtomicBool, AtomicUsize, Duration, MAX_CLASS_CODE, MAX_WAKE_LATENCY_US, MODEL_PRIORITY, Model,
    Ordering, SCHED_SNAPSHOT, SchedPolicy, TICK_PERIOD_MS, TICKER_PRIORITY, UART_TICKER_STACK_SIZE,
    WAKE_SAMPLES, WAKE_WARMUP, WorkBuffer, ax_monotonic_time, infer,
    line::{Command, LINE_LIMIT, Line},
    println, spawn_model_task, thread,
};

// At 115200 8N1 the 128-byte RX FIFO takes about 11 ms to fill.
const RX_POLL_MS: u64 = if cfg!(feature = "p4-cumulative") {
    2
} else {
    5
};
static RECEIVED_INPUT: AtomicBool = AtomicBool::new(false);
static TICKER_STARTED: AtomicBool = AtomicBool::new(false);
static IN_PROBE: AtomicBool = AtomicBool::new(false);
static IN_INFERENCE: AtomicBool = AtomicBool::new(false);
static IDLE: WakeWindow = WakeWindow::new();
static PROBES: WakeWindow = WakeWindow::new();

struct WakeWindow {
    wakes: AtomicUsize,
    max_us: AtomicUsize,
    overruns: AtomicUsize,
    inference_wakes: AtomicUsize,
}

impl WakeWindow {
    const fn new() -> Self {
        Self {
            wakes: AtomicUsize::new(0),
            max_us: AtomicUsize::new(0),
            overruns: AtomicUsize::new(0),
            inference_wakes: AtomicUsize::new(0),
        }
    }

    fn record(&self, latency: Duration) {
        // The ticker is the sole writer. Publish completion only after the last metric.
        let wakes = self.wakes.load(Ordering::Relaxed);
        if wakes >= WAKE_WARMUP + WAKE_SAMPLES {
            return;
        }
        if wakes >= WAKE_WARMUP {
            let us = latency.as_micros().min(usize::MAX as u128) as usize;
            self.max_us.fetch_max(us, Ordering::Relaxed);
            if us as u64 > MAX_WAKE_LATENCY_US {
                self.overruns.fetch_add(1, Ordering::Relaxed);
            }
            if IN_INFERENCE.load(Ordering::Relaxed) {
                self.inference_wakes.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.wakes.store(wakes + 1, Ordering::Release);
    }

    fn report_when_complete(&self, mode: &str, reported: &mut bool) {
        if !*reported && self.wakes.load(Ordering::Acquire) == WAKE_WARMUP + WAKE_SAMPLES {
            *reported = true;
            println!(
                "UART_SCHED mode={mode} period_ms={TICK_PERIOD_MS} \
                 threshold_us={MAX_WAKE_LATENCY_US} samples={WAKE_SAMPLES} max_us={} overruns={} \
                 inference_wakes={}",
                self.max_us.load(Ordering::Relaxed),
                self.overruns.load(Ordering::Relaxed),
                self.inference_wakes.load(Ordering::Relaxed),
            );
        }
    }
}

fn ticker() {
    let mut deadline = ax_monotonic_time();
    loop {
        deadline += Duration::from_millis(TICK_PERIOD_MS);
        thread::sleep_until(deadline);
        let resumed = ax_monotonic_time();
        let latency = resumed.saturating_sub(deadline);
        if IN_PROBE.load(Ordering::Relaxed) {
            PROBES.record(latency);
        } else if !RECEIVED_INPUT.load(Ordering::Relaxed) {
            IDLE.record(latency);
        }
        // Match the fixed-input experiment: no catch-up sample after a stall.
        deadline = deadline.max(resumed);
    }
}

/// Starts the wake ticker once, after the READY handshake.
pub(super) fn start_ticker() {
    if TICKER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let handle = spawn_model_task("uart-ticker", UART_TICKER_STACK_SIZE, TICKER_PRIORITY, ticker);
    core::mem::forget(handle);
}

pub(super) fn serve(model: &Model, buffer: &mut WorkBuffer) -> ! {
    thread::set_current_policy(SchedPolicy::Fifo {
        priority: MODEL_PRIORITY,
    })
    .expect("set UART FIFO policy");
    let mut line = Line::new();
    let mut rx = [0; 128];
    // The terminal must wait for READY; do not treat boot-time bytes as a request.
    let _ = console::read_bytes(&mut rx);
    println!("P4_UART_READY line_limit={LINE_LIMIT} eol=LF_or_CRLF");
    start_ticker();

    let mut idle_reported = false;
    let mut request_reported = false;
    loop {
        let n = console::read_bytes(&mut rx);
        if n != 0 {
            // One outstanding line: timestamp the FIFO drain that yielded its LF.
            let received = ax_monotonic_time();
            RECEIVED_INPUT.store(true, Ordering::Relaxed);
            for &byte in &rx[..n] {
                if let Some(command) = line.push(byte) {
                    IN_PROBE.store(matches!(command, Command::Probe(_)), Ordering::Relaxed);
                    reply(command, model, buffer, received);
                    IN_PROBE.store(false, Ordering::Relaxed);
                }
            }
        }
        IDLE.report_when_complete("idle", &mut idle_reported);
        PROBES.report_when_complete("requests", &mut request_reported);
        if n == 0 {
            thread::sleep(Duration::from_millis(RX_POLL_MS));
        }
    }
}

fn respond(status: &str, detail: fmt::Arguments<'_>, received: Duration) {
    // This demo is the only console writer once the fixed-input tasks exit.
    // Time the first byte handed to TX, not the transmission of the full reply.
    console::write_bytes(&status.as_bytes()[..1]);
    let us = ax_monotonic_time().saturating_sub(received).as_micros();
    println!("{}{detail} reply_us={us}", &status[1..]);
}

fn reply(command: Command<'_>, model: &Model, buffer: &mut WorkBuffer, received: Duration) {
    match command {
        Command::Help => respond("OK ", format_args!("commands=help,probe_<UTF-8>"), received),
        Command::Error(reason) => respond("ERR ", format_args!("{reason}"), received),
        Command::Probe(text) => {
            IN_INFERENCE.store(true, Ordering::Relaxed);
            let result = infer(model, text, buffer, None);
            IN_INFERENCE.store(false, Ordering::Relaxed);
            let code = match result {
                Ok((code, ..)) => code,
                Err(error) => {
                    respond("ERR ", format_args!("INFERENCE {error}"), received);
                    return;
                }
            };
            let [a, b, c] = buffer.scores;
            let intent = match code {
                0 => "wake",
                1 => "preempt",
                MAX_CLASS_CODE => {
                    respond("unknown ", format_args!("scores={a},{b},{c}"), received);
                    return;
                }
                _ => unreachable!("unexpected model class"),
            };
            let samples = SCHED_SNAPSHOT.busy_samples.load(Ordering::Relaxed);
            if samples == 0 {
                respond(
                    "NO_DATA ",
                    format_args!("intent={intent} scores={a},{b},{c}"),
                    received,
                );
            } else if code == 1 {
                let count = SCHED_SNAPSHOT
                    .wakes_overlapping_inference
                    .load(Ordering::Relaxed);
                respond(
                    "OK ",
                    format_args!(
                        "intent={intent} scores={a},{b},{c} samples={samples} \
                         preempted_during_inference={count}"
                    ),
                    received,
                );
            } else {
                let max_us = SCHED_SNAPSHOT.busy_max_us.load(Ordering::Relaxed);
                let overruns = SCHED_SNAPSHOT.busy_overruns.load(Ordering::Relaxed);
                respond(
                    "OK ",
                    format_args!(
                        "intent={intent} scores={a},{b},{c} samples={samples} max_us={max_us} \
                         overruns={overruns}"
                    ),
                    received,
                );
            }
        }
    }
}
