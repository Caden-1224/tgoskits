//! UART and wake-latency sampling run in separate FIFO tasks.

use core::fmt;

use ax_std::{
    os::arceos::api::{modules::ax_hal::console, time::ax_monotonic_time},
    println,
    string::String,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread::{self, SchedPolicy},
    time::Duration,
};

use super::line::{Command, LINE_LIMIT, Line};

const UART_PRIORITY: u8 = 1;
const TICKER_PRIORITY: u8 = 10;
const UART_TICKER_STACK_SIZE: usize = if cfg!(feature = "p4-freertos") {
    6 * 1024
} else {
    8 * 1024
};

/// Predefined periodic wake interval and acceptance threshold.
const TICK_PERIOD_MS: u64 = 10;
const WAKE_SAMPLES: usize = 100;
const WAKE_WARMUP: usize = 5;
const MAX_WAKE_LATENCY_US: u64 = 15_000;

#[cfg(feature = "smp")]
fn spawn_uart_task(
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
        .expect("spawn pinned uart task")
}

#[cfg(not(feature = "smp"))]
fn spawn_uart_task(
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
        .expect("spawn uart task")
}

// At 115200 8N1 the 128-byte RX FIFO takes about 11 ms to fill.
const RX_POLL_MS: u64 = if cfg!(feature = "p4-cumulative") {
    2
} else {
    5
};
static RECEIVED_INPUT: AtomicBool = AtomicBool::new(false);
static TICKER_STARTED: AtomicBool = AtomicBool::new(false);
static IN_ECHO: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
static CONSOLE_READY_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
static FIRST_HELP_REPORTED: AtomicBool = AtomicBool::new(false);
static IDLE: WakeWindow = WakeWindow::new();
static ECHOES: WakeWindow = WakeWindow::new();

struct WakeWindow {
    wakes: AtomicUsize,
    max_us: AtomicUsize,
    overruns: AtomicUsize,
}

impl WakeWindow {
    const fn new() -> Self {
        Self {
            wakes: AtomicUsize::new(0),
            max_us: AtomicUsize::new(0),
            overruns: AtomicUsize::new(0),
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
        }
        self.wakes.store(wakes + 1, Ordering::Release);
    }

    fn report_when_complete(&self, mode: &str, reported: &mut bool) {
        if !*reported && self.wakes.load(Ordering::Acquire) == WAKE_WARMUP + WAKE_SAMPLES {
            *reported = true;
            println!(
                "UART_SCHED mode={mode} period_ms={TICK_PERIOD_MS} \
                 threshold_us={MAX_WAKE_LATENCY_US} samples={WAKE_SAMPLES} max_us={} overruns={}",
                self.max_us.load(Ordering::Relaxed),
                self.overruns.load(Ordering::Relaxed),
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
        if IN_ECHO.load(Ordering::Relaxed) {
            ECHOES.record(latency);
        } else if !RECEIVED_INPUT.load(Ordering::Relaxed) {
            IDLE.record(latency);
        }
        // No catch-up sample after a stall.
        deadline = deadline.max(resumed);
    }
}

/// Starts the wake ticker once, after the READY handshake.
pub(super) fn start_ticker() {
    if TICKER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let handle = spawn_uart_task(
        "uart-ticker",
        UART_TICKER_STACK_SIZE,
        TICKER_PRIORITY,
        ticker,
    );
    core::mem::forget(handle);
}

pub(super) fn serve() -> ! {
    thread::set_current_policy(SchedPolicy::Fifo {
        priority: UART_PRIORITY,
    })
    .expect("set UART FIFO policy");
    let mut line = Line::new();
    let mut rx = [0; 128];
    // The terminal must wait for READY; do not treat boot-time bytes as a request.
    let _ = console::read_bytes(&mut rx);
    #[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
    {
        let at_ns = axplat_esp32p4::boot_probe::boot_elapsed_ns();
        CONSOLE_READY_NS.store(at_ns, Ordering::Release);
        println!("P4_BOOT_PHASE phase=console_ready at_ns={at_ns}");
    }
    if cfg!(feature = "p4-quiet-demo") {
        println!("Serial console ready. Send help for commands. End each command with LF or CRLF.");
    } else {
        println!("P4_UART_READY line_limit={LINE_LIMIT} eol=LF_or_CRLF");
    }
    start_ticker();

    let mut idle_reported = false;
    let mut request_reported = false;
    #[cfg(all(feature = "p4-quiet-demo", target_arch = "riscv32"))]
    let mut live = super::demo::Live::default();
    loop {
        let n = console::read_bytes(&mut rx);
        if n != 0 {
            // One outstanding line: timestamp the FIFO drain that yielded its LF.
            let received = ax_monotonic_time();
            RECEIVED_INPUT.store(true, Ordering::Relaxed);
            for &byte in &rx[..n] {
                if let Some(command) = line.push(byte) {
                    #[cfg(all(feature = "p4-quiet-demo", target_arch = "riscv32"))]
                    match command {
                        Command::Watch(n) => {
                            live.watch(n);
                            continue;
                        }
                        Command::Alarm(seconds) => {
                            live.alarm(ax_monotonic_time(), seconds);
                            continue;
                        }
                        Command::Demo("stop") => {
                            live.stop();
                            continue;
                        }
                        _ => {}
                    }
                    IN_ECHO.store(matches!(command, Command::Echo(_)), Ordering::Relaxed);
                    reply(command, received);
                    IN_ECHO.store(false, Ordering::Relaxed);
                }
            }
        }
        if !cfg!(feature = "p4-quiet-demo") {
            IDLE.report_when_complete("idle", &mut idle_reported);
            ECHOES.report_when_complete("requests", &mut request_reported);
        }
        #[cfg(all(feature = "p4-quiet-demo", target_arch = "riscv32"))]
        live.poll(ax_monotonic_time());
        if n == 0 {
            thread::sleep(Duration::from_millis(RX_POLL_MS));
        }
    }
}

fn respond(status: &str, detail: fmt::Arguments<'_>, received: Duration) {
    // This demo is the only console writer.
    // Time the first byte handed to TX, not the transmission of the full reply.
    console::write_bytes(&status.as_bytes()[..1]);
    let us = ax_monotonic_time().saturating_sub(received).as_micros();
    println!("{}{detail} reply_us={us}", &status[1..]);
}

fn reply(command: Command<'_>, received: Duration) {
    match command {
        Command::Help => {
            #[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
            let first_help_ns = if FIRST_HELP_REPORTED.swap(true, Ordering::AcqRel) {
                None
            } else {
                Some(axplat_esp32p4::boot_probe::boot_elapsed_ns())
            };
            if cfg!(feature = "p4-quiet-demo") {
                println!(
                    "Live: watch [1..10] | timer <1..60 seconds> | stop\nInfo: status | freertos \
                     | timer | timing | echo <text>"
                );
            } else {
                respond("OK ", format_args!("commands=help,echo_<UTF-8>"), received);
            }
            #[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
            if let Some(at_ns) = first_help_ns {
                let ready_ns = CONSOLE_READY_NS.load(Ordering::Acquire);
                println!(
                    "P4_BOOT_PHASE phase=first_help at_ns={at_ns} wait_ns={} \
                     request_to_reply_us={}",
                    at_ns.saturating_sub(ready_ns),
                    ax_monotonic_time().saturating_sub(received).as_micros(),
                );
            }
        }
        #[cfg(all(feature = "p4-quiet-demo", target_arch = "riscv32"))]
        Command::Demo(command) => super::demo::reply(command),
        #[cfg(all(feature = "p4-quiet-demo", not(target_arch = "riscv32")))]
        Command::Demo(_) => respond("ERR ", format_args!("P4_REQUIRED"), received),
        #[cfg(feature = "p4-quiet-demo")]
        Command::Watch(_) | Command::Alarm(_) => {
            respond("ERR ", format_args!("P4_REQUIRED"), received)
        }
        Command::Error(reason) => respond("ERR ", format_args!("{reason}"), received),
        Command::Echo(text) => respond("OK ", format_args!("echo={text}"), received),
    }
}

#[cfg(all(feature = "p4-quiet-demo", target_arch = "riscv32"))]
pub(super) fn report_timing() {
    for (mode, window) in [("idle", &IDLE), ("echo", &ECHOES)] {
        let samples = window
            .wakes
            .load(Ordering::Acquire)
            .saturating_sub(WAKE_WARMUP);
        println!(
            "UART {mode}: {samples} wakeups, worst delay {} us, limit {MAX_WAKE_LATENCY_US} us, \
             {} over the limit.",
            window.max_us.load(Ordering::Relaxed),
            window.overruns.load(Ordering::Relaxed)
        );
    }
}
