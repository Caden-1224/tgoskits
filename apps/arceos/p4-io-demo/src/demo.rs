//! Plain-language responses for a serial terminal connected directly to the board.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ax_std::{
    sync::Arc,
    time::{Duration, SoftwareTimer},
};

#[cfg(feature = "p4-freertos")]
use super::freertos_probe;
use super::println;

fn blinks() -> usize {
    #[cfg(feature = "p4-freertos")]
    {
        freertos_probe::blinks()
    }
    #[cfg(not(feature = "p4-freertos"))]
    {
        0
    }
}

fn blinky_started() -> bool {
    #[cfg(feature = "p4-freertos")]
    {
        freertos_probe::blinky_started()
    }
    #[cfg(not(feature = "p4-freertos"))]
    {
        false
    }
}

// The UART loop owns both activities, so asynchronous output never splits a reply.
#[derive(Default)]
pub(super) struct Live {
    last_rx: usize,
    remaining: u8,
    timer: Option<SoftwareTimer>,
    alarm: Option<(Duration, u8, Arc<AtomicBool>)>,
}

impl Live {
    #[cfg(all(feature = "smp", not(feature = "p4-uart-bench")))]
    pub(super) fn active(&self) -> bool {
        self.remaining != 0 || self.alarm.is_some()
    }

    pub(super) fn watch(&mut self, n: u8) {
        self.last_rx = blinks();
        self.remaining = n;
        println!("Watching {n} new messages. Try: timer 3 | stop");
    }

    pub(super) fn alarm(&mut self, now: Duration, seconds: u8) {
        let delay = Duration::from_secs(seconds.into());
        let fired = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&fired);
        self.alarm = None;
        let timer = self.timer.get_or_insert_with(SoftwareTimer::new);
        match timer.start_once(
            delay,
            Arc::new(move || signal.store(true, Ordering::Release)),
        ) {
            Ok(()) => {
                self.alarm = Some((now + delay, seconds, fired));
                println!("[Timer] {seconds}s countdown started. Send stop to cancel.");
            }
            Err(error) => {
                println!("[Timer] Could not start: {error:?}");
            }
        }
    }

    pub(super) fn stop(&mut self) {
        let watching = self.remaining != 0;
        self.remaining = 0;
        if self.alarm.take().is_some() {
            match self.timer.as_ref().expect("timer for pending alarm").stop() {
                Ok(true) => {
                    println!("[Timer] Cancelled.");
                }
                Ok(false) => {
                    println!("[Timer] Already expired.");
                }
                Err(error) => {
                    println!("[Timer] Stop error: {error:?}");
                }
            }
        } else if !watching {
            println!("No active watch or timer.");
        }
        if watching {
            println!("Watch off. FreeRTOS tasks still running.");
        }
    }

    pub(super) fn next_timeout(&self, now: Duration) -> Option<Duration> {
        let mut next = None;
        if let Some((deadline, _, fired)) = &self.alarm
            && !fired.load(Ordering::Acquire)
        {
            next = Some(deadline.saturating_sub(now).max(Duration::from_millis(1)));
        }
        if self.remaining != 0 {
            // Blinky publishes once per second. Frequent FIFO console wakes
            // can starve the lower-priority sender on the same hart.
            let poll = Duration::from_millis(200);
            next = Some(next.map_or(poll, |current| current.min(poll)));
        }
        next
    }

    pub(super) fn poll(&mut self, now: Duration) {
        if let Some((deadline, previous, fired)) = &mut self.alarm {
            if fired.load(Ordering::Acquire) {
                self.alarm = None;
                println!("[Timer] TIME UP! (software timer callback fired)");
            } else {
                let left = deadline
                    .saturating_sub(now)
                    .as_nanos()
                    .div_ceil(1_000_000_000) as u8;
                if left != 0 && left < *previous {
                    *previous = left;
                    println!("[Timer] {left}s ...");
                }
            }
        }
        if self.remaining != 0 {
            let received = blinks();
            while self.remaining != 0 && self.last_rx != received {
                self.last_rx = self.last_rx.wrapping_add(1);
                self.remaining -= 1;
                println!(
                    "[FreeRTOS] Tx -- 100 --> Queue --> Rx | verified #{}",
                    self.last_rx
                );
                if self.remaining == 0 {
                    println!("Watch complete. Tasks continue in the background.");
                }
            }
        }
    }
}

static CHECKS_RAN: AtomicBool = AtomicBool::new(false);
static FREERTOS_RAN: AtomicBool = AtomicBool::new(false);
static FREERTOS_OK: AtomicBool = AtomicBool::new(false);
static PERIODIC_CALLS: AtomicUsize = AtomicUsize::new(0);

#[cfg(not(feature = "p4-uart-bench"))]
pub(super) fn set_periodic_calls(calls: usize) {
    PERIODIC_CALLS.store(calls, Ordering::Relaxed);
}

pub(super) fn set_boot_result(checks_ran: bool, freertos_ok: Option<bool>) {
    CHECKS_RAN.store(checks_ran, Ordering::Relaxed);
    if let Some(ok) = freertos_ok {
        FREERTOS_RAN.store(true, Ordering::Relaxed);
        FREERTOS_OK.store(ok, Ordering::Relaxed);
    }
}

pub(super) fn reply(command: &str) {
    match command {
        "status" => {
            if !CHECKS_RAN.load(Ordering::Relaxed) {
                let blinky = if blinky_started() {
                    "running"
                } else {
                    "not started"
                };
                println!(
                    "Boot checks: NOT RUN. FreeRTOS cumulative probe: NOT RUN; blinky tasks: \
                     {blinky}."
                );
            } else {
                let freertos = if FREERTOS_RAN.load(Ordering::Relaxed) {
                    result(FREERTOS_OK.load(Ordering::Relaxed))
                } else {
                    "NOT RUN"
                };
                println!("Boot checks: scheduler PASS, timers PASS, FreeRTOS demo {freertos}.");
            }
            #[cfg(not(feature = "p4-uart-bench"))]
            super::dma::status();
        }
        "freertos" => {
            let received = blinks();
            println!("FreeRTOS blinky: sender (Tx) -> queue -> receiver (Rx)");
            println!("Rx verified {received} messages with payload 100.");
            println!("Send freertos again in a few seconds to see the live count increase.");
        }
        "timer" => {
            if !CHECKS_RAN.load(Ordering::Relaxed) {
                println!("Boot timer checks: NOT RUN (fast demo).");
            } else {
                println!(
                    "Boot check: the one-shot timer fired once. The periodic timer fired {} times \
                     and stopped on request.",
                    PERIODIC_CALLS.load(Ordering::Relaxed),
                );
            }
        }
        "timing" | "wake" => super::uart::report_timing(),
        _ => unreachable!(),
    }
}

fn result(ok: bool) -> &'static str {
    if ok { "PASS" } else { "FAIL" }
}
