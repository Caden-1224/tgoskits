use core::fmt;

use ax_runtime::console::{RxFlag, RxItem};
#[cfg(not(feature = "p4-static-ticker"))]
use ax_std::string::String;
use ax_std::{
    os::arceos::api::{modules::ax_hal::console, time::ax_monotonic_time},
    println,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread::{self, SchedPolicy},
    time::Duration,
};

#[cfg(all(
    target_arch = "riscv32",
    feature = "smp",
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
))]
use super::experiment;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
))]
use super::integrated_io;
use super::line::{Command, LINE_LIMIT, Line};

// Drain the bounded queue ahead of the RX worker and the FIFO 1 timer service.
const UART_PRIORITY: u8 = if cfg!(all(
    feature = "smp",
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
)) {
    3
} else {
    1
};

const TICKER_PRIORITY: u8 = 10;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
))]
const IO_UART_PRIORITY: u8 = 9;
#[cfg(not(feature = "p4-static-ticker"))]
const UART_TICKER_STACK_SIZE: usize = if cfg!(feature = "p4-freertos") {
    6 * 1024
} else {
    8 * 1024
};

const TICK_PERIOD_MS: u64 = 10;
const WAKE_SAMPLES: usize = 100;
const WAKE_WARMUP: usize = 5;
const MAX_WAKE_LATENCY_US: u64 = 15_000;

#[cfg(all(feature = "smp", not(feature = "p4-static-ticker")))]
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

#[cfg(all(not(feature = "smp"), not(feature = "p4-static-ticker")))]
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

// Bounds housekeeping/reporting latency when no command deadline is active.
const IDLE_WAIT_MS: u64 = 1_000;
// Polling fallback cadence if taking the runtime input capability fails.
const FALLBACK_POLL_MS: u64 = if cfg!(feature = "p4-cumulative") {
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

// Samples 10 ms deadline wake latency.
fn ticker() {
    let mut deadline = ax_monotonic_time();
    loop {
        #[cfg(all(
            target_arch = "riscv32",
            feature = "smp",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        if experiment::observe() {
            deadline = ax_monotonic_time();
        }
        deadline += Duration::from_millis(TICK_PERIOD_MS);
        thread::sleep_until(deadline);
        let resumed = ax_monotonic_time();
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        super::dma::observe();
        let latency = resumed.saturating_sub(deadline);
        if IN_ECHO.load(Ordering::Relaxed) {
            ECHOES.record(latency);
        } else if !RECEIVED_INPUT.load(Ordering::Relaxed) {
            IDLE.record(latency);
        }
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        if let Some(next) = integrated_io::tick(deadline, resumed) {
            deadline = next;
            continue;
        }
        // No catch-up sample after a stall.
        deadline = deadline.max(resumed);
    }
}

/// Starts the wake ticker once, before advertising the console.
pub(super) fn start_ticker() {
    if TICKER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    #[cfg(feature = "p4-static-ticker")]
    let handle = {
        // Leave the remaining heap for the FreeRTOS demo and IRQ console.
        use ax_runtime::task::sched::{CpuId, RtPriority};
        ax_runtime::thread::spawn_static(
            "uart-ticker",
            CpuId::new(0),
            RtPriority::new(TICKER_PRIORITY).unwrap(),
            ticker,
        )
        .expect("spawn static uart ticker")
    };
    #[cfg(not(feature = "p4-static-ticker"))]
    let handle = spawn_uart_task(
        "uart-ticker",
        UART_TICKER_STACK_SIZE,
        TICKER_PRIORITY,
        ticker,
    );
    #[cfg(all(
        target_arch = "riscv32",
        feature = "smp",
        feature = "p4-demo-console",
        not(feature = "p4-uart-bench")
    ))]
    experiment::register_observer(handle);
    #[cfg(not(all(
        target_arch = "riscv32",
        feature = "smp",
        feature = "p4-demo-console",
        not(feature = "p4-uart-bench")
    )))]
    core::mem::forget(handle);
}

pub(super) fn serve() -> ! {
    thread::set_current_policy(SchedPolicy::Fifo {
        priority: UART_PRIORITY,
    })
    .expect("set UART FIFO policy");
    #[cfg(all(
        target_arch = "riscv32",
        feature = "smp",
        feature = "p4-demo-console",
        not(feature = "p4-uart-bench")
    ))]
    let route = experiment::route().expect("select UART IRQ CPU");
    #[cfg(all(target_arch = "riscv32", not(feature = "smp")))]
    assert!(
        matches!(option_env!("P4_UART_GROUP"), None | Some("A")),
        "single core requires A"
    );
    // Taking the unique input capability replaces the polling FIFO reader with
    // the UART0 IRQ -> bounded queue -> task path. The ISR is the only reader.
    #[cfg(all(feature = "p4-uart-bench-poll", target_arch = "riscv32"))]
    let input: Option<ax_runtime::console::TaskConsoleInput> = {
        // Boot ROM/bootloader console bytes can remain in the device FIFO.
        // Drain them before READY so they cannot prefix the first command.
        let mut stale = [0u8; 128];
        while console::read_bytes(&mut stale) != 0 {}
        let _ = axplat_esp32p4::poll_rx_overflow();
        while console::read_bytes(&mut stale) != 0 {}
        None
    };
    #[cfg(not(all(feature = "p4-uart-bench-poll", target_arch = "riscv32")))]
    let input = match ax_runtime::console::take_input() {
        Ok(input) => Some(input),
        Err(error) => {
            assert!(
                option_env!("P4_UART_GROUP").is_none(),
                "IRQ input required for P4_UART_GROUP: {error}"
            );
            println!("P4_UART_FALLBACK mode=polling");
            // The IRQ path drains stale boot bytes during init; polling owns
            // the FIFO directly and must do the same before READY.
            let mut stale = [0u8; 128];
            while console::read_bytes(&mut stale) != 0 {}
            None
        }
    };
    let mut line = Line::new();
    let mut rx = [RxItem::default(); 128];
    let transport = if cfg!(feature = "p4-uart-bench-poll") {
        "uart0-poll"
    } else if input.is_some() {
        "uart0-rx-irq"
    } else {
        "polling-fallback"
    };
    #[cfg(all(
        target_arch = "riscv32",
        feature = "smp",
        feature = "p4-demo-console",
        not(feature = "p4-uart-bench")
    ))]
    let mut experiment = experiment::Console::new(
        route,
        transport,
        input.as_ref().map(|input| input.event_waker()),
    );
    #[cfg(all(
        target_arch = "riscv32",
        feature = "p4-demo-console",
        not(feature = "p4-uart-bench")
    ))]
    {
        super::dma::init();
        integrated_io::init_memory();
    }
    // Publish readiness only after the observer has been registered. The
    // benchmark owns the static slot and initializes its own sampler below.
    if !cfg!(feature = "p4-uart-bench") {
        start_ticker();
    }
    #[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
    {
        let at_ns = axplat_esp32p4::boot_probe::boot_elapsed_ns();
        CONSOLE_READY_NS.store(at_ns, Ordering::Release);
        println!("P4_BOOT_PHASE phase=console_ready at_ns={at_ns}");
    }
    if cfg!(feature = "p4-quiet-demo") {
        println!(
            "Serial console ready ({transport}). Send help for commands. End each command with LF \
             or CRLF."
        );
    } else {
        println!(
            "Serial console ready ({transport}). Send help for commands. End each command with LF \
             or CRLF."
        );
        println!("P4_UART_READY line_limit={LINE_LIMIT} eol=LF_or_CRLF transport={transport}");
    }
    #[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
    {
        use ax_runtime::task::{
            sched::{CpuId, CpuSet},
            thread::current::set_current_thread_affinity,
        };
        let mut affinity = CpuSet::empty(ax_runtime::CPU_CAPACITY);
        assert!(affinity.insert(CpuId::new(0)));
        set_current_thread_affinity(affinity).expect("pin UART task to CPU0");
        let mode = if cfg!(feature = "p4-uart-bench-poll") {
            "poll"
        } else {
            "irq"
        };
        super::bench::init();
        println!(
            "P4_UART_BENCH_READY mode={mode} transport={transport} cpu={} task_priority={} \
             rx_poll_ms={FALLBACK_POLL_MS} other_core_load=idle",
            ax_runtime::hal::percpu::this_cpu_id(),
            UART_PRIORITY,
        );
    }

    let mut idle_reported = false;
    let mut request_reported = false;
    let mut discarding = false;
    #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
    let mut live = super::demo::Live::default();
    loop {
        #[cfg(all(
            target_arch = "riscv32",
            feature = "smp",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        if experiment.poll(input.as_ref()) {
            line.reset();
            discarding = false;
        }
        let now = ax_monotonic_time();
        let n = match input.as_ref() {
            Some(input) => input.try_read(&mut rx),
            None => {
                #[cfg(all(feature = "p4-uart-bench-poll", target_arch = "riscv32"))]
                if axplat_esp32p4::poll_rx_overflow() {
                    note_overflow(&mut line, &mut discarding, false);
                }
                let mut byte = [0u8; 1];
                let n = console::read_bytes(&mut byte);
                if n != 0 {
                    rx[0] = RxItem::Byte {
                        byte: byte[0],
                        flag: RxFlag::Normal,
                    };
                }
                n
            }
        };
        if n != 0 {
            // One IRQ drain can contain a complete line or only a fragment.
            let received = now;
            RECEIVED_INPUT.store(true, Ordering::Relaxed);
            for item in &rx[..n] {
                match *item {
                    RxItem::Byte { byte, .. } => {
                        #[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
                        super::bench::count_rx_byte();
                        #[cfg(all(
                            target_arch = "riscv32",
                            feature = "smp",
                            feature = "p4-demo-console",
                            not(feature = "p4-uart-bench")
                        ))]
                        experiment.byte(discarding);
                        if resync_after_overflow(byte, &mut discarding) {
                            continue;
                        }
                        if let Some(command) = line.push(byte) {
                            #[cfg(all(
                                target_arch = "riscv32",
                                feature = "smp",
                                feature = "p4-demo-console",
                                not(feature = "p4-uart-bench")
                            ))]
                            if !integrated_io::active()
                                && experiment.handle(&command, live.active())
                            {
                                continue;
                            }
                            #[cfg(all(
                                target_arch = "riscv32",
                                feature = "p4-demo-console",
                                not(feature = "p4-uart-bench")
                            ))]
                            if integrated_io::active() {
                                match command {
                                    Command::Demo("stop") => {
                                        integrated_io::request_stop();
                                        respond("OK ", format_args!("io=draining"), received);
                                        continue;
                                    }
                                    Command::Demo("status") | Command::Echo(_) | Command::Help => {}
                                    _ => {
                                        respond("ERR ", format_args!("io_active"), received);
                                        continue;
                                    }
                                }
                            }
                            #[cfg(all(
                                target_arch = "riscv32",
                                feature = "p4-demo-console",
                                not(feature = "p4-uart-bench")
                            ))]
                            if matches!(command, Command::Io { .. }) && live.active() {
                                respond(
                                    "ERR ",
                                    format_args!("stop_watch_or_timer_first"),
                                    received,
                                );
                                continue;
                            }
                            #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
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
                    RxItem::Overrun => {
                        #[cfg(all(
                            target_arch = "riscv32",
                            feature = "smp",
                            feature = "p4-demo-console",
                            not(feature = "p4-uart-bench")
                        ))]
                        if experiment.active() {
                            experiment.overflow();
                            note_overflow(&mut line, &mut discarding, true);
                            continue;
                        }
                        note_overflow(&mut line, &mut discarding, false);
                    }
                }
            }
        }
        #[cfg(all(
            target_arch = "riscv32",
            feature = "smp",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        if experiment.active() {
            // Drain queued batches and rearm RX before registering another wait.
            if n != 0 {
                continue;
            }
            input
                .as_ref()
                .expect("IRQ experiment")
                .wait_event_until(None, || experiment.finished())
                .expect("wait for experiment input");
            continue;
        }
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        if integrated_io::active() {
            integrated_io::poll();
            if !integrated_io::active() {
                thread::set_current_policy(SchedPolicy::Fifo {
                    priority: UART_PRIORITY,
                })
                .expect("restore UART FIFO policy");
            }
        }
        if !cfg!(feature = "p4-quiet-demo") {
            IDLE.report_when_complete("idle", &mut idle_reported);
            ECHOES.report_when_complete("requests", &mut request_reported);
        }
        #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
        live.poll(ax_monotonic_time());
        #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
        let live_timeout = live.next_timeout(now);
        #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
        let timeout = live_timeout.unwrap_or(Duration::from_millis(IDLE_WAIT_MS));
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        let timeout = if integrated_io::active() {
            timeout.min(Duration::from_millis(200))
        } else {
            timeout
        };
        #[cfg(not(all(feature = "p4-demo-console", target_arch = "riscv32")))]
        let timeout = Duration::from_millis(IDLE_WAIT_MS);
        if let Some(input) = input.as_ref() {
            // In the IRQ benchmark, an idle receiver has no work until RX.
            // Do not arm a periodic console timeout alongside the sampler.
            #[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
            if live_timeout.is_none() {
                input
                    .wait_event_until(None, || false)
                    .expect("wait for benchmark UART0 input");
                continue;
            }
            input
                .wait_event_until_timeout(None, timeout, || false)
                .expect("wait for UART0 input");
        } else if n == 0 {
            thread::sleep(Duration::from_millis(FALLBACK_POLL_MS));
        }
    }
}

/// Drop the partial line; the device FIFO tail was already reset by the
/// platform IRQ handler (or polling overflow probe).
fn note_overflow(line: &mut Line, discarding: &mut bool, silent: bool) {
    let first = !*discarding;
    line.reset();
    *discarding = true;
    #[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
    super::bench::count_overflow();
    if first && !silent {
        println!("P4_UART_RX_OVERFLOW discarded_partial_line");
    }
}

/// Overflow lost the start of a line; ignore its remainder until the next LF.
fn resync_after_overflow(byte: u8, discarding: &mut bool) -> bool {
    if !*discarding {
        return false;
    }
    #[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
    super::bench::count_discarded_byte();
    if byte == b'\n' {
        *discarding = false;
    }
    true
}

pub(super) fn respond(status: &str, detail: fmt::Arguments<'_>, received: Duration) {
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
                if cfg!(feature = "p4-demo-console") {
                    println!("Live: watch [1..10] | timer <1..60 seconds> | stop");
                    println!("Info: status | freertos | timer | timing | wake | echo <text>");
                }
            }
            #[cfg(all(
                target_arch = "riscv32",
                feature = "smp",
                feature = "p4-demo-console",
                not(feature = "p4-uart-bench")
            ))]
            println!(
                "Experiment: devices | tasks | exp start idle|burst | exp status | stop | exp \
                 export"
            );
            #[cfg(all(
                target_arch = "riscv32",
                feature = "p4-demo-console",
                not(feature = "p4-uart-bench")
            ))]
            println!(
                "DMA: dma test | status\nSD: sd info | sd read <lba> <count> | sd test-timeout \
                 <lba> <count>"
            );
            #[cfg(all(
                target_arch = "riscv32",
                feature = "p4-demo-console",
                not(feature = "p4-uart-bench")
            ))]
            println!("I/O: io run idle|cpu|gdma | io test-timeout | status | stop");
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
        #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
        Command::Demo(command) => {
            super::demo::reply(command);
            #[cfg(not(feature = "p4-uart-bench"))]
            if command == "status" {
                integrated_io::status();
            }
        }
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        Command::Io {
            mode,
            timeout_probe,
        } => match integrated_io::start(mode, timeout_probe) {
            Ok(()) => {
                // Keep stop/status responsive ahead of the FIFO 8 checker,
                // without changing the FIFO 10 ticker or the default UART gate.
                thread::set_current_policy(SchedPolicy::Fifo {
                    priority: IO_UART_PRIORITY,
                })
                .expect("set I/O UART FIFO policy");
                respond("OK ", format_args!("io=started"), received);
            }
            Err(error) => respond("ERR ", format_args!("{error}"), received),
        },
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        Command::DmaTest => super::dma::start(),
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        Command::SdInfo => {
            use ax_runtime::p4_sdmmc::{self, Error};
            match p4_sdmmc::info() {
                Ok(info) => respond(
                    "OK ",
                    format_args!(
                        "sd=ready blocks={} block_bytes=512 addressing={} clock_hz=400000 width=1",
                        info.blocks,
                        if info.block_addressed {
                            "block"
                        } else {
                            "byte"
                        }
                    ),
                    received,
                ),
                Err(Error::Device(axplat_esp32p4::sdmmc::Error::NoResponse)) => {
                    respond("OK ", format_args!("sd=no_response"), received)
                }
                Err(error) => respond("ERR ", format_args!("sd={error:?}"), received),
            }
        }
        #[cfg(all(
            target_arch = "riscv32",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        Command::SdRead {
            lba,
            count,
            withhold_irq,
        } => {
            use ax_runtime::p4_sdmmc::{self, Error};
            match p4_sdmmc::read(lba, count, withhold_irq) {
                Ok(report) => respond(
                    "OK ",
                    format_args!(
                        "sd=read lba={lba} blocks={count} bytes={} crc32={:08x?} guards=ok \
                         irq_hart={} resume_hart={} elapsed_us={}",
                        report.summary.bytes,
                        &report.summary.crc32[..usize::from(count)],
                        report.irq_hart,
                        report.resume_hart,
                        report.elapsed_us
                    ),
                    received,
                ),
                Err(Error::Timeout {
                    resume_hart,
                    elapsed_us,
                }) => respond(
                    "ERR ",
                    format_args!("sd=timeout resume_hart={resume_hart} elapsed_us={elapsed_us}"),
                    received,
                ),
                Err(error) => respond("ERR ", format_args!("sd={error:?}"), received),
            }
        }
        #[cfg(all(
            not(target_arch = "riscv32"),
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        Command::DmaTest | Command::SdInfo | Command::SdRead { .. } | Command::Io { .. } => {
            respond("ERR ", format_args!("P4_REQUIRED"), received)
        }
        #[cfg(all(feature = "p4-demo-console", not(target_arch = "riscv32")))]
        Command::Demo(_) => respond("ERR ", format_args!("P4_REQUIRED"), received),
        #[cfg(feature = "p4-demo-console")]
        Command::Watch(_) | Command::Alarm(_) => {
            respond("ERR ", format_args!("P4_REQUIRED"), received)
        }
        #[cfg(all(
            feature = "smp",
            feature = "p4-demo-console",
            not(feature = "p4-uart-bench")
        ))]
        Command::Experiment(_) => respond("ERR ", format_args!("P4_REQUIRED"), received),
        #[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
        Command::Bench(arg) => super::bench::handle(arg, received),
        #[cfg(all(feature = "p4-uart-bench", not(target_arch = "riscv32")))]
        Command::Bench(_) => respond("ERR ", format_args!("P4_REQUIRED"), received),
        Command::Error(reason) => respond("ERR ", format_args!("{reason}"), received),
        Command::Echo(text) => {
            #[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
            super::bench::count_echo_ok();
            respond("OK ", format_args!("echo={text}"), received)
        }
    }
}

#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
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
